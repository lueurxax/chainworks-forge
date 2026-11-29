mod output_discovery;
mod release_agent;

#[cfg(unix)]
use output_discovery::sec001_mkdirall_dirfd_unix;
use output_discovery::{
    bounded_meta_root_artifact_paths,
    build_declared_output_discovery_settlement_with_generated_run_state,
    commit_p090_staged_repair_materialization, declared_artifact_digest,
    declared_output_has_accepted_discovery_decision,
    enforce_changed_files_manifest_evidence_status, enforce_generated_run_state_status,
    generated_run_state_failed, materialize_validated_discovery_decisions,
    merge_repair_captured_outputs, merge_repair_discovery_settlements,
    path_looks_like_directory_target, publish_p090_committed_repair_artifact_generations,
    settle_agent_outputs_from_discovery_decisions, stage_p090_repair_materialization,
    stamp_carry_forward_report, trusted_output_root_for_run, write_discovered_output,
    DeclaredOutputDiscoverySettlement, P090StagedRepairMaterialization,
};

use std::collections::{BTreeMap, HashSet};
use std::fmt;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::{Instant, UNIX_EPOCH};

use anyhow::{Context, Error, Result};
use serde::de::DeserializeOwned;
use serde::Serialize;
use sha2::{Digest, Sha256};
use sqlx::{Row, SqlitePool};
use tokio::time::{sleep, Duration};
use tracing::{debug, error, info, warn};

use crate::release::{
    coordinator::ReleaseResult,
    git::{GitPushReceipt, ReleaseManifest},
    receipt::DeliveryReceiptBuilder,
};
use acp::session::{finalize_provider_session_store_capture, ProviderSessionStoreArchiveContext};
use acp::AcpRuntimeManager;
use db::repos::{
    agent_execution_discovery_diagnostics, agent_execution_runtime_facts,
    agent_execution_runtime_receipts, agent_executions, agent_retry_budget_ledger,
    artifact_contracts, artifacts, code_writer_completion_receipts, escalation as escalation_repo,
    evidence_spool_refs, ideas, legacy_discovery_overrides, output_contract_repair as ocr_repo,
    p080, projections, provider_sessions, retry_operator_instructions, rollout_contract_checks,
    runs, scheduler, sessions, stages, storage_health, validation, work_items, workflow_conflicts,
};
use db::work_item::{WorkItem, WorkItemKind, WorkItemStatus};
use db::write_class::{WriteLane, WriteResult};
use db::writer::{class_a_operation, DbWriter};
use domain::agent::{
    AgentExecutionRuntimeFacts, AgentExecutionRuntimePromptReceiptRecord,
    AgentExecutionRuntimeReceiptRecord, AgentFailureKind, AgentOutputSettlement, AgentStatus,
    OperatorActionHint,
};
use domain::artifact::{Artifact, ArtifactFormat};
use domain::artifact_contracts::{
    contract_status_allowed_values, known_contract_id, parse_implementation_self_assessment_v2,
    ActiveArtifactGenerationInput, ArtifactSourceGenerationClaimKey, ContractParseContext,
    SourceGenerationImportDecision, IMPLEMENTATION_SELF_ASSESSMENT_ARTIFACT_PATH,
    IMPLEMENTATION_SELF_ASSESSMENT_V2_CONTRACT_ID,
};
use domain::code_writer_completion::{
    CodeWriterCompletionOutputDecisionRecord, CodeWriterCompletionReceiptRecord,
    CodeWriterCompletionTextCaptureRecord, CodeWriterOutputSettlementRow,
};
use domain::continuation::ResurrectionPhase;
use domain::discovery::{
    AgentExecutionDiscoveryDiagnostics, DiscoveryDiagnosticsV1, ExpectedOutputSpec,
    LegacyBroadDiscoveryPolicy, OutputDiscoveryDecision, OutputDiscoveryReason,
    OutputDiscoveryStatus, PrePromptExpectedOutputMetadata, StdDiscoveryFilesystem,
    DISCOVERY_DIAGNOSTICS_V1_SCHEMA_VERSION,
};
use domain::ids::RunId;
use domain::provider::ProviderFamily;
use domain::retry_authority::AdvanceRunPayloadV1;
use domain::run::DeliveryConfiguration;
use workflow::catalog::{AgentCatalogFile, AgentEntry};

const MAX_P086_OUTPUT_ONLY_SOURCE_SNAPSHOT_BYTES: u64 = 2 * 1024 * 1024;
const TERMINAL_INVOKE_RECOVERY_SWEEP_INTERVAL: std::time::Duration =
    std::time::Duration::from_secs(10);

async fn append_retry_operator_instruction_for_invocation(
    pool: &SqlitePool,
    payload: &serde_json::Value,
    work_item_id: &str,
    run_id: RunId,
    stage_id: &str,
    stage_execution_id: Option<domain::ids::StageExecutionId>,
    agent_execution_id: domain::ids::AgentExecutionId,
    prompt: &mut String,
) -> Result<bool> {
    let payload_instruction = payload
        .get("operator_retry_instruction")
        .cloned()
        .map(serde_json::from_value::<domain::retry_instruction::OperatorRetryInstructionPayload>)
        .transpose()
        .context("parse operator_retry_instruction payload")?;

    let mut tx = pool.begin().await?;
    let delivery =
        retry_operator_instructions::find_delivery_for_work_item_tx(&mut tx, work_item_id).await?;
    let Some(delivery) = delivery else {
        if payload_instruction.is_some() {
            anyhow::bail!(
                "P065 retry instruction payload for work item {work_item_id} has no durable delivery"
            );
        }
        return Ok(false);
    };
    let Some(payload_instruction) = payload_instruction else {
        if delivery.status == domain::retry_instruction::RetryInstructionDeliveryStatus::Pending {
            retry_operator_instructions::mark_failed_tx(
                &mut tx,
                &delivery.delivery_id,
                "missing_operator_retry_instruction_payload",
            )
            .await?;
            tx.commit().await?;
        }
        anyhow::bail!(
            "P065 durable delivery {} has no operator_retry_instruction payload",
            delivery.delivery_id
        );
    };
    let binding = retry_operator_instructions::find_binding_by_id_tx(&mut tx, &delivery.binding_id)
        .await?
        .with_context(|| {
            format!(
                "P065 retry instruction binding {} is missing",
                delivery.binding_id
            )
        })?;
    let retry_stage_execution_id = stage_execution_id.context(
        "P065 retry instruction cannot be delivered to an invocation without stage execution identity",
    )?;
    let canonical_instruction =
        domain::retry_instruction::validate_operator_instruction(&binding.instruction_text)
            .map_err(|error| {
                anyhow::anyhow!("invalid durable P065 operator instruction: {error}")
            })?;
    let canonical_sha256 = domain::retry_instruction::instruction_sha256(&canonical_instruction);

    let mismatch = if binding.run_id != run_id {
        Some("run_id")
    } else if binding.stage_id != stage_id {
        Some("stage_id")
    } else if binding.retry_stage_execution_id != retry_stage_execution_id {
        Some("retry_stage_execution_id")
    } else if payload_instruction.binding_id != binding.binding_id {
        Some("binding_id")
    } else if payload_instruction.journal_id != binding.journal_id {
        Some("journal_id")
    } else if payload_instruction.scope_kind != binding.scope_kind {
        Some("scope_kind")
    } else if payload_instruction.instruction != canonical_instruction {
        Some("instruction")
    } else if payload_instruction.instruction_sha256 != binding.instruction_sha256
        || binding.instruction_sha256 != canonical_sha256
    {
        Some("instruction_sha256")
    } else if delivery.binding_id != binding.binding_id {
        Some("delivery_binding_id")
    } else if delivery.work_item_id.as_deref() != Some(work_item_id) {
        Some("delivery_work_item_id")
    } else {
        None
    };
    if let Some(field) = mismatch {
        if delivery.status == domain::retry_instruction::RetryInstructionDeliveryStatus::Pending {
            retry_operator_instructions::mark_failed_tx(
                &mut tx,
                &delivery.delivery_id,
                &format!("operator_retry_instruction_{field}_mismatch"),
            )
            .await?;
            tx.commit().await?;
        }
        anyhow::bail!(
            "P065 retry instruction delivery {} failed closed: {field} mismatch",
            delivery.delivery_id
        );
    }
    if delivery.status == domain::retry_instruction::RetryInstructionDeliveryStatus::Failed {
        anyhow::bail!(
            "P065 retry instruction delivery {} is already failed: {}",
            delivery.delivery_id,
            delivery.failure_reason.as_deref().unwrap_or("unspecified")
        );
    }
    if delivery.status == domain::retry_instruction::RetryInstructionDeliveryStatus::Delivered
        && delivery.agent_execution_id != Some(agent_execution_id)
    {
        anyhow::bail!(
            "P065 retry instruction delivery {} is already bound to a different agent execution",
            delivery.delivery_id
        );
    }

    append_operator_retry_instruction_prompt(
        prompt,
        &canonical_instruction,
        &binding.instruction_sha256,
    );
    if delivery.status == domain::retry_instruction::RetryInstructionDeliveryStatus::Pending {
        retry_operator_instructions::mark_delivered_for_agent_tx(
            &mut tx,
            &delivery.delivery_id,
            agent_execution_id,
        )
        .await?;
    }
    tx.commit().await?;
    Ok(true)
}

fn append_operator_retry_instruction_prompt(
    prompt: &mut String,
    instruction: &str,
    instruction_sha256: &str,
) {
    prompt.push_str(
        "\n\n### One-shot Operator Retry Instruction\n\
         Apply this instruction only to this retry-created invocation and only within the frozen workflow and proposal boundaries. If it conflicts with frozen truth, report the conflict instead of broadening scope.\n",
    );
    prompt.push_str(&format!(
        "Instruction SHA-256: `{instruction_sha256}`\n<operator_retry_instruction>\n"
    ));
    prompt.push_str(instruction);
    prompt.push_str("\n</operator_retry_instruction>\n");
}

async fn close_invalidated_acp_sessions<F, Fut>(
    invalidated_generation_ids: &[String],
    mut close_session: F,
) -> Vec<(String, Result<(), String>)>
where
    F: FnMut(String) -> Fut,
    Fut: Future<Output = Result<()>>,
{
    let mut outcomes = Vec::with_capacity(invalidated_generation_ids.len());
    for generation_id in invalidated_generation_ids {
        let outcome = close_session(generation_id.clone())
            .await
            .map_err(|error| error.to_string());
        outcomes.push((generation_id.clone(), outcome));
    }
    outcomes
}

use crate::contracts::{
    artifact_format_for_companion_output, artifact_format_for_machine_output,
    build_captured_outputs_from_discovery_decisions, build_expected_output_specs,
    build_validation_failure_record, validate_task_outputs, CapturedOutput, DeclaredOutput,
    TaskValidationSummary,
};
use crate::event_bus::EventSender;
use crate::failure_classifier::{
    classify_observation, observation_from_acp_error_message, RuntimeFailureClassification,
};
use crate::git_manifest::{generate_changed_files_manifest_if_declared, GitManifestStatus};
use crate::housekeeping::{GeneratedStateHousekeeper, GeneratedStateHousekeepingConfig};
use crate::orchestrator::Orchestrator;
use crate::recovery::RecoveryService;
use crate::session::fingerprint::{
    binding_fingerprint, invocation_owner_key, BindingFingerprintInput, InvocationOwnerKeyInput,
};
use crate::session::policy::{
    ensure_policy, invalidate_generation_after_missing_required_outputs,
    invalidate_generation_after_missing_required_outputs_tx, SessionPolicyDecision,
    SessionPolicyInput,
};
use crate::side_effects::{run_unresolved_effects_preflight, DurableEffectCoordinator};
use crate::work_queue::WorkQueue;
use crate::worktree_fingerprint::{
    capture_worktree_fingerprint_v1, CapturePhase, WorkChangeKind, WorktreeFingerprintInput,
    WorktreeFingerprintV1,
};
use domain::side_effect::EffectKind;

const ACTIVE_PROMPT_CLOSE_AUTO_RECOVERY_MAX_ATTEMPTS: i64 = 3;
const SESSION_IDENTITY_CONFLICT_AUTO_RECOVERY_MAX_ATTEMPTS: i64 = 1;
const DEFAULT_PROVIDER_QUOTA_RETRY_DELAY_SECONDS: i64 = 30 * 60;
const APPROVED_PROPOSAL_OUTPUT_NAME: &str = "approved_proposal";
const IMPLEMENTATION_STARTED_STAGE_ID: &str = "state_7_implementation_started";
const FREEZE_PROPOSAL_TASK_NAME: &str = "freeze_proposal_and_provision_worktree";
const LEGACY_FREEZE_PROPOSAL_TASK_NAME: &str = "freeze_approved_proposal_and_prepare_worktree";
const XCODE_SHIM_REQUIRES_FRESH_SESSION_REASON: &str = "xcode_shim_requires_fresh_session";

#[derive(Debug)]
struct WorkItemRequeued {
    work_item_id: String,
    reason: &'static str,
}

impl fmt::Display for WorkItemRequeued {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "work item {} requeued for {}",
            self.work_item_id, self.reason
        )
    }
}

impl std::error::Error for WorkItemRequeued {}

struct DbXcodeRuntimeObservationSink {
    pool: SqlitePool,
    events: EventSender,
}

#[async_trait::async_trait]
impl acp::XcodeRuntimeObservationSink for DbXcodeRuntimeObservationSink {
    async fn append_xcode_runtime_observation(
        &self,
        agent_execution_id: domain::ids::AgentExecutionId,
        update: domain::xcode_runtime::XcodeRuntimeObservationUpdate,
    ) -> Result<()> {
        agent_executions::append_xcode_runtime_observation(&self.pool, agent_execution_id, update)
            .await?;
        self.publish_xcode_runtime_observation_append(agent_execution_id)
            .await;
        Ok(())
    }
}

impl DbXcodeRuntimeObservationSink {
    async fn publish_xcode_runtime_observation_append(
        &self,
        agent_execution_id: domain::ids::AgentExecutionId,
    ) {
        let execution = match agent_executions::find_by_id(&self.pool, agent_execution_id).await {
            Ok(Some(execution)) => execution,
            Ok(None) => {
                warn!(
                    agent_execution_id = %agent_execution_id,
                    "Xcode runtime observation append notification skipped: agent execution missing"
                );
                return;
            }
            Err(error) => {
                warn!(
                    agent_execution_id = %agent_execution_id,
                    error = %error,
                    "Xcode runtime observation append notification skipped: agent execution lookup failed"
                );
                return;
            }
        };
        let Some(stage_execution_id) = execution.stage_execution_id else {
            return;
        };
        let stage = match stages::find_by_id(&self.pool, stage_execution_id).await {
            Ok(Some(stage)) => stage,
            Ok(None) => {
                warn!(
                    agent_execution_id = %agent_execution_id,
                    stage_execution_id = %stage_execution_id,
                    "Xcode runtime observation append notification skipped: stage missing"
                );
                return;
            }
            Err(error) => {
                warn!(
                    agent_execution_id = %agent_execution_id,
                    stage_execution_id = %stage_execution_id,
                    error = %error,
                    "Xcode runtime observation append notification skipped: stage lookup failed"
                );
                return;
            }
        };
        let _ = self
            .events
            .send(domain::events::DomainEvent::StageStatusChanged {
                run_id: stage.run_id,
                stage_execution_id,
                status: stage.status,
            });
    }
}

struct DbAcpPromptProgressSink {
    pool: SqlitePool,
    events: EventSender,
}

#[async_trait::async_trait]
impl acp::AcpPromptProgressSink for DbAcpPromptProgressSink {
    async fn record_acp_prompt_progress(&self, update: acp::AcpPromptProgressUpdate) -> Result<()> {
        let Some(generation_id) = update.session_generation_id.as_deref() else {
            return Ok(());
        };
        sessions::touch_generation_activity(&self.pool, generation_id, chrono::Utc::now()).await?;
        persist_prompt_sent_session_binding(&self.pool, &update).await?;
        if matches!(update.kind, acp::AcpPromptProgressKind::PromptSent) {
            crate::run_carry_forward::approval::record_prompt_sent(&self.pool, &update).await?;
        }
        if let Some(title) = update.title.as_deref() {
            let _ = self
                .events
                .send(domain::events::DomainEvent::RuntimeTimelineEvent {
                    run_id: update.run_id,
                    stage_id: update.stage_id.clone(),
                    agent_id: update.agent_id.clone(),
                    provider: update.provider.clone(),
                    event_kind: acp_prompt_progress_kind_label(&update.kind).to_string(),
                    title: title.to_string(),
                    detail: update.detail.clone(),
                    surface_label: update.surface_label.clone().unwrap_or_else(|| {
                        acp_prompt_progress_kind_label(&update.kind).to_string()
                    }),
                    session_generation_id: update.session_generation_id.clone(),
                });
        }
        if let Some(stage_execution_id) = update.stage_execution_id.as_deref() {
            match stage_execution_id.parse::<domain::ids::StageExecutionId>() {
                Ok(stage_execution_id) => {
                    if let Ok(Some(stage)) =
                        stages::find_by_id(&self.pool, stage_execution_id).await
                    {
                        let _ = self
                            .events
                            .send(domain::events::DomainEvent::StageStatusChanged {
                                run_id: stage.run_id,
                                stage_execution_id,
                                status: stage.status,
                            });
                    }
                }
                Err(error) => {
                    warn!(
                        stage_execution_id = %stage_execution_id,
                        error = %error,
                        "ACP prompt progress notification skipped: invalid stage execution id"
                    );
                }
            }
        }
        Ok(())
    }
}

async fn persist_prompt_sent_session_binding(
    pool: &SqlitePool,
    update: &acp::AcpPromptProgressUpdate,
) -> Result<()> {
    if !matches!(update.kind, acp::AcpPromptProgressKind::PromptSent) {
        return Ok(());
    }
    let Some(generation_id) = update.session_generation_id.as_deref() else {
        return Ok(());
    };

    // The terminal result is not guaranteed to arrive: a daemon interruption
    // after session/prompt previously lost the only durable provider-session
    // bridge needed by recovery.
    sessions::update_generation_runtime_session(
        pool,
        generation_id,
        &update.provider_session_id,
        0,
    )
    .await?;
    provider_sessions::insert_or_ignore(
        pool,
        &update.provider_session_id,
        &update.run_id.to_string(),
        update
            .agent_execution_id
            .as_ref()
            .map(|agent_execution_id| agent_execution_id.to_string())
            .as_deref(),
        &update.provider,
    )
    .await?;
    provider_sessions::update_lifecycle_state(pool, &update.provider_session_id, "live").await?;
    Ok(())
}

fn acp_prompt_progress_kind_label(kind: &acp::AcpPromptProgressKind) -> &'static str {
    match kind {
        acp::AcpPromptProgressKind::PromptSent => "prompt_sent",
        acp::AcpPromptProgressKind::MessageReceived => "message_received",
        acp::AcpPromptProgressKind::MeaningfulProgress => "meaningful_progress",
        acp::AcpPromptProgressKind::ProviderLocalActivity => "provider_local_activity",
    }
}

struct DbAcpProviderLaunchGate {
    pool: SqlitePool,
}

#[cfg(test)]
mod p039_launch_tests {
    use super::*;
    use acp::adapters::AcpProviderLaunchGate;

    #[tokio::test]
    async fn p039_all_provider_launches_refuse_a_fenced_source() {
        let pool = db::pool::create_pool("sqlite::memory:").await.unwrap();
        db::writer::register_shared_writer(
            &pool,
            Arc::new(db::writer::DbWriter::new(pool.clone())),
        )
        .await
        .unwrap();
        let run = domain::ids::RunId::new();
        let idea = uuid::Uuid::new_v4().to_string();
        sqlx::query(
            "INSERT INTO ideas(id,title,body,created_at) VALUES (?,'I','B','2026-09-20T00:00:00Z')",
        )
        .bind(&idea)
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query("INSERT INTO runs(id,idea_id,status,workflow_id,workflow_title,workspace_root,artifact_root,started_at) VALUES (?,?,'blocked','w','W','/repo','/meta','2026-09-20T00:00:00Z')").bind(run.to_string()).bind(&idea).execute(&pool).await.unwrap();
        db::repos::run_continuations::reserve(
            &pool,
            &db::repos::run_continuations::Reservation {
                source_run_id: run.to_string(),
                caller_fingerprint: "operator".into(),
                caller_request_id: uuid::Uuid::new_v4().to_string(),
                intent_sha256: "a".repeat(64),
                plan_ref: "plan".into(),
                plan_sha256: "b".repeat(64),
                target_ref: "target".into(),
                source_witness_sha256: "c".repeat(64),
                reason: "test".into(),
            },
        )
        .await
        .unwrap();
        let gate = DbAcpProviderLaunchGate { pool: pool.clone() };
        for provider in ["codex", "claude", "gemini", "auggie", "junie"] {
            let req:acp::ExecutionRequest=serde_json::from_value(serde_json::json!({"run_id":run,"stage_id":"s","agent_id":"writer","provider":provider,"workspace_root":"/repo","prompt":"test"})).unwrap();
            let error = gate
                .before_provider_launch(&req, None)
                .await
                .expect_err(provider);
            assert!(
                error.to_string().contains("continuation_in_progress"),
                "{provider}: {error}"
            );
        }
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM provider_sessions")
                .fetch_one(&pool)
                .await
                .unwrap(),
            0
        );
    }
}

#[async_trait::async_trait]
impl acp::adapters::AcpProviderLaunchGate for DbAcpProviderLaunchGate {
    async fn before_provider_launch(
        &self,
        req: &acp::ExecutionRequest,
        _runtime_tool_path_preflight_json: Option<&str>,
    ) -> Result<()> {
        db::repos::run_continuations::check_source_guard(&self.pool, &req.run_id.to_string())
            .await?;
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClaimedInvokeAgentStart {
    pub work_item_id: String,
    pub source_work_item_id: String,
    pub run_id: domain::ids::RunId,
    pub stage_execution_id: domain::ids::StageExecutionId,
    pub agent_execution_id: domain::ids::AgentExecutionId,
    pub session_generation_id: Option<String>,
    pub artifact_claim_key: domain::artifact_contracts::ArtifactSourceGenerationClaimKey,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InvokeAgentCapacityConfig {
    pub max_active_total: usize,
    pub max_active_per_run: usize,
    pub max_active_xcode_mcp: usize,
    pub provider_caps: std::collections::HashMap<String, usize>,
}

#[derive(Clone, Debug)]
struct DeclaredContractImportResult {
    validation_summary: Option<TaskValidationSummary>,
    final_agent_status: AgentStatus,
    degraded_outputs_satisfy_stage: bool,
    output_settlement: domain::agent::AgentOutputSettlement,
}

#[derive(Debug)]
enum PreparedDeclaredContractImport {
    RunStateAdvisory(ActiveArtifactGenerationInput),
    /// ContractGeneration carries the generation input and the byte count of the
    /// captured output (for late-output byte cap enforcement per P083).
    ContractGeneration(ActiveArtifactGenerationInput, i64),
}

impl InvokeAgentCapacityConfig {
    fn unbounded() -> Self {
        Self {
            max_active_total: usize::MAX,
            max_active_per_run: usize::MAX,
            max_active_xcode_mcp: usize::MAX,
            provider_caps: std::collections::HashMap::new(),
        }
    }
}

fn invoke_agent_start_capacity_from_domain(
    capacity: &domain::provider::InvokeAgentCapacityConfig,
) -> InvokeAgentCapacityConfig {
    InvokeAgentCapacityConfig {
        max_active_total: capacity.global_active_agent_executions,
        max_active_per_run: capacity.per_run_active_agent_executions,
        max_active_xcode_mcp: capacity.xcode_mcp_active_invocations,
        provider_caps: capacity
            .provider_caps
            .iter()
            .map(|(provider, cap)| (provider.to_string(), *cap))
            .collect(),
    }
}

async fn resolve_escalation_chain_candidate(
    pool: &SqlitePool,
    run_id: RunId,
    stage_id: &str,
    stage_execution_id: &str,
    agent_id: &str,
    backend_profile_id_override: Option<&str>,
) -> Result<Option<EscalationChainCandidate>> {
    let Some(run) = db::repos::runs::find_by_id(pool, run_id).await? else {
        return Ok(None);
    };
    let Some(plan) = crate::command_handler::compile_run_plan_from_snapshot(&run)? else {
        return Ok(None);
    };
    if plan.escalation_policies.is_empty() {
        return Ok(None);
    }

    let backend_profile_id: Option<String> =
        backend_profile_id_override.map(String::from).or_else(|| {
            plan.states
                .get(stage_id)
                .and_then(|state| state.owner.backend_profile_id.clone())
        });

    let Some(resolved) = workflow::escalation_policy::resolve_policy_for_agent(
        &plan.escalation_policies,
        stage_id,
        agent_id,
        backend_profile_id.as_deref(),
    ) else {
        return Ok(None);
    };
    let Some(policy_snapshot) = plan
        .escalation_policies
        .iter()
        .find(|policy| policy.policy_id == resolved.policy_id)
    else {
        return Err(anyhow::anyhow!(
            "escalation_policy_resolution_internal_error: resolved policy {} is absent from frozen plan",
            resolved.policy_id
        ));
    };

    let existing_ledger = escalation_repo::find_ledger_by_chain_key(
        pool,
        run_id,
        stage_id,
        stage_execution_id,
        agent_id,
        &resolved.policy_id,
    )
    .await?;
    let (resolved_tier_id, resolved_tier_kind_raw) = if let Some(existing) = &existing_ledger {
        if existing.policy_hash == resolved.policy_hash {
            if let Some(current_tier_id) = existing.current_tier_id.as_deref() {
                let Some(current_tier) = policy_snapshot
                    .tiers
                    .iter()
                    .find(|tier| tier.tier_id == current_tier_id)
                else {
                    return Err(anyhow::anyhow!(
                        "escalation_policy_drift: existing ledger {} current_tier_id={} is not present in frozen policy {}",
                        existing.id,
                        current_tier_id,
                        resolved.policy_id
                    ));
                };
                (current_tier.tier_id.clone(), current_tier.kind.clone())
            } else {
                (
                    resolved.first_tier_id.clone(),
                    resolved.first_tier_kind_raw.clone(),
                )
            }
        } else {
            (
                resolved.first_tier_id.clone(),
                resolved.first_tier_kind_raw.clone(),
            )
        }
    } else {
        (
            resolved.first_tier_id.clone(),
            resolved.first_tier_kind_raw.clone(),
        )
    };

    let now = chrono::Utc::now();
    let ledger_candidate = domain::escalation::EscalationLedger {
        id: uuid::Uuid::new_v4().to_string(),
        run_id,
        stage_id: stage_id.to_string(),
        stage_execution_id: Some(stage_execution_id.to_string()),
        agent_id: agent_id.to_string(),
        policy_id: resolved.policy_id.clone(),
        policy_hash: resolved.policy_hash.clone(),
        status_raw: "active".to_string(),
        current_tier_id: Some(resolved_tier_id.clone()),
        current_tier_kind_raw: Some(resolved_tier_kind_raw.clone()),
        chain_attempt_index: 0,
        trigger_raw: None,
        pause_reason_raw: None,
        operator_action_hint: None,
        runbook_anchor: None,
        created_at: now,
        updated_at: now,
    };

    Ok(Some((
        ledger_candidate,
        resolved_tier_id,
        resolved_tier_kind_raw,
        None,
    )))
}

/// Targeted P058 retries keep a single durable escalation ledger across new
/// stage executions. The fallback profile may not match the policy's original
/// `applies_to` profile, so resolving only from the current payload would start
/// an unrelated chain and lose the next-tier transition after a retry failure.
async fn resolve_targeted_p058_retry_candidate(
    pool: &SqlitePool,
    payload: &serde_json::Value,
    run_id: RunId,
    stage_id: &str,
    agent_id: &str,
) -> Result<Option<EscalationChainCandidate>> {
    let is_operator_targeted_retry = payload
        .pointer("/targeted_retry/reason")
        .and_then(serde_json::Value::as_str)
        == Some("operator_targeted_retry");
    let Some(escalation) = targeted_p058_escalation_context(pool, payload).await? else {
        return Ok(None);
    };
    let ledger_id = escalation
        .get("ledger_id")
        .and_then(serde_json::Value::as_str)
        .context("targeted P058 retry escalation is missing ledger_id")?;
    let payload_tier_id = escalation
        .get("tier_id")
        .and_then(serde_json::Value::as_str)
        .context("targeted P058 retry escalation is missing tier_id")?;

    let ledger = escalation_repo::find_ledger_by_id(pool, ledger_id)
        .await?
        .with_context(|| format!("targeted P058 retry ledger {ledger_id} is missing"))?;
    if ledger.run_id != run_id || ledger.stage_id != stage_id || ledger.agent_id != agent_id {
        anyhow::bail!(
            "targeted P058 retry ledger identity mismatch: ledger {} belongs to run {} stage {} agent {}, not run {} stage {} agent {}",
            ledger.id,
            ledger.run_id,
            ledger.stage_id,
            ledger.agent_id,
            run_id,
            stage_id,
            agent_id,
        );
    }
    if ledger.status_raw != "active" {
        if is_operator_targeted_retry
            && matches!(ledger.status_raw.as_str(), "paused" | "exhausted")
        {
            // An explicit operator retry is a new attempt after the prior escalation
            // chain reached a terminal pause. Preserve that ledger for audit, but do
            // not inherit it into the new execution. Returning None lets the normal
            // resolver create a fresh active chain from the retry payload's current
            // catalog binding. Automatic retries remain fail-closed below.
            return Ok(None);
        }
        anyhow::bail!(
            "targeted P058 retry ledger {} is not active ({})",
            ledger.id,
            ledger.status_raw
        );
    }
    let tier_id = ledger
        .current_tier_id
        .as_deref()
        .context("targeted P058 retry ledger is missing current_tier_id")?
        .to_string();
    let tier_kind_raw = ledger
        .current_tier_kind_raw
        .as_deref()
        .context("targeted P058 retry ledger is missing current_tier_kind_raw")?
        .to_string();
    if tier_id != payload_tier_id {
        anyhow::bail!(
            "targeted P058 retry tier mismatch: payload requests {}, active ledger {} is at {}",
            payload_tier_id,
            ledger.id,
            tier_id
        );
    }

    let backend_override = resolve_targeted_p058_retry_backend_override(
        pool,
        run_id,
        &ledger,
        &tier_id,
        &tier_kind_raw,
    )
    .await?;

    Ok(Some((ledger, tier_id, tier_kind_raw, backend_override)))
}

/// An active targeted-retry ledger is the authority for the escalation tier.
/// When that tier selects a backend profile, re-resolve it from the frozen plan
/// instead of inheriting the source work item's stale provider binding.
async fn resolve_targeted_p058_retry_backend_override(
    pool: &SqlitePool,
    run_id: RunId,
    ledger: &domain::escalation::EscalationLedger,
    tier_id: &str,
    tier_kind_raw: &str,
) -> Result<Option<EscalationBackendProfileOverride>> {
    if tier_kind_raw != "backend_profile" {
        return Ok(None);
    }
    let Some(run) = db::repos::runs::find_by_id(pool, run_id).await? else {
        return Ok(None);
    };
    let Some(plan) = crate::command_handler::compile_run_plan_from_snapshot(&run)? else {
        return Ok(None);
    };
    let policy = plan
        .escalation_policies
        .iter()
        .find(|policy| policy.policy_id == ledger.policy_id)
        .with_context(|| {
            format!(
                "targeted P058 retry ledger {} references policy {} absent from the frozen plan",
                ledger.id, ledger.policy_id
            )
        })?;
    let tier = policy
        .tiers
        .iter()
        .find(|tier| tier.tier_id == tier_id)
        .with_context(|| {
            format!(
                "targeted P058 retry ledger {} references tier {} absent from frozen policy {}",
                ledger.id, tier_id, ledger.policy_id
            )
        })?;
    if tier.kind != "backend_profile" {
        anyhow::bail!(
            "targeted P058 retry ledger {} declares backend_profile tier {}, but frozen policy {} defines kind {}",
            ledger.id,
            tier_id,
            ledger.policy_id,
            tier.kind
        );
    }
    resolve_escalation_backend_profile_override(&run, tier)?
        .with_context(|| {
            format!(
            "targeted P058 retry ledger {} tier {} does not resolve to a frozen backend profile",
            ledger.id, tier_id
        )
        })
        .map(Some)
}

/// P058 tier selection belongs to the durable ledger. A targeted retry may be
/// created from an earlier attempt whose copied payload still names the prior
/// tier, so refresh that non-authoritative snapshot before claiming the work.
async fn refresh_targeted_p058_retry_escalation_context(
    pool: &SqlitePool,
    payload: &mut serde_json::Value,
    run_id: RunId,
    stage_id: &str,
    agent_id: &str,
) -> Result<bool> {
    let Some(source_escalation) = targeted_p058_escalation_context(pool, payload).await? else {
        return Ok(false);
    };
    let Some(ledger_id) = source_escalation
        .get("ledger_id")
        .and_then(serde_json::Value::as_str)
        .map(str::to_string)
    else {
        return Ok(false);
    };
    let Some(ledger) = escalation_repo::find_ledger_by_id(pool, &ledger_id).await? else {
        return Ok(false);
    };
    if ledger.run_id != run_id || ledger.stage_id != stage_id || ledger.agent_id != agent_id {
        anyhow::bail!(
            "targeted P058 retry ledger identity mismatch: ledger {} belongs to run {} stage {} agent {}, not run {} stage {} agent {}",
            ledger.id,
            ledger.run_id,
            ledger.stage_id,
            ledger.agent_id,
            run_id,
            stage_id,
            agent_id,
        );
    }
    if ledger.status_raw != "active" {
        return Ok(false);
    }
    let tier_id = ledger
        .current_tier_id
        .as_deref()
        .context("targeted P058 retry ledger is missing current_tier_id")?;
    let tier_kind_raw = ledger
        .current_tier_kind_raw
        .as_deref()
        .context("targeted P058 retry ledger is missing current_tier_kind_raw")?;

    let Some(targeted_retry) = payload
        .get_mut("targeted_retry")
        .and_then(serde_json::Value::as_object_mut)
    else {
        return Ok(false);
    };
    let escalation = targeted_retry
        .entry("escalation")
        .or_insert_with(|| serde_json::json!({}));
    let escalation = escalation
        .as_object_mut()
        .context("targeted P058 retry escalation must be an object")?;

    let mut changed = false;
    for (key, value) in [
        ("ledger_id", ledger.id),
        ("policy_id", ledger.policy_id),
        ("tier_id", tier_id.to_string()),
        ("tier_kind_raw", tier_kind_raw.to_string()),
        ("trigger_raw", ledger.trigger_raw.unwrap_or_default()),
    ] {
        if escalation.get(key).and_then(serde_json::Value::as_str) != Some(value.as_str()) {
            escalation.insert(key.to_string(), serde_json::Value::String(value));
            changed = true;
        }
    }
    let chain_attempt_index = serde_json::json!(ledger.chain_attempt_index);
    if escalation.get("chain_attempt_index") != Some(&chain_attempt_index) {
        escalation.insert("chain_attempt_index".to_string(), chain_attempt_index);
        changed = true;
    }
    Ok(changed)
}

/// Recover the P058 ledger reference from the targeted retry payload or its
/// bounded source-work-item ancestry. Older auto-contract retries rebuilt
/// `targeted_retry` and dropped `escalation`; an operator retry adds one more
/// source hop, so two durable references are sufficient for recovery.
async fn targeted_p058_escalation_context(
    pool: &SqlitePool,
    payload: &serde_json::Value,
) -> Result<Option<serde_json::Value>> {
    let mut current = payload.clone();
    for _ in 0..=2 {
        if let Some(escalation) = current.pointer("/targeted_retry/escalation") {
            return Ok(Some(escalation.clone()));
        }
        let Some(source_work_item_id) = current
            .pointer("/targeted_retry/source_work_item_id")
            .and_then(serde_json::Value::as_str)
        else {
            return Ok(None);
        };
        let Some(source_item) = work_items::find_by_id(pool, source_work_item_id).await? else {
            return Ok(None);
        };
        let Ok(source_payload) =
            serde_json::from_str::<serde_json::Value>(&source_item.payload_json)
        else {
            return Ok(None);
        };
        current = source_payload;
    }

    Ok(None)
}

type EscalationChainCandidate = (
    domain::escalation::EscalationLedger,
    String,
    String,
    Option<EscalationBackendProfileOverride>,
);

#[derive(Debug, Clone)]
struct EscalationBackendProfileOverride {
    backend_profile_id: String,
    provider: String,
    model: Option<String>,
    effort: Option<String>,
    max_turns: Option<u32>,
    temperature: Option<f64>,
}

fn resolve_escalation_backend_profile_override(
    run: &domain::run::Run,
    tier: &workflow::plan::EscalationTierSnapshot,
) -> Result<Option<EscalationBackendProfileOverride>> {
    let Some(target_backend_profile_id) = tier.backend_profile_id.as_deref() else {
        return Ok(None);
    };
    let Some(catalog_snapshot_json) = run.catalog_snapshot_json.as_deref() else {
        return Ok(None);
    };
    let catalog: AgentCatalogFile = serde_json::from_str(catalog_snapshot_json)
        .context("parse frozen catalog snapshot for escalation backend override")?;
    let Some(profiles) = catalog.backend_profiles.as_ref() else {
        return Ok(None);
    };
    let Some(profile) = profiles.get(target_backend_profile_id) else {
        return Ok(None);
    };
    let provider = ProviderFamily::canonicalize_alias(&profile.provider).with_context(|| {
        format!(
            "escalation tier '{}' references backend_profile '{}' with unknown provider '{}'",
            tier.tier_id, target_backend_profile_id, profile.provider
        )
    })?;

    Ok(Some(EscalationBackendProfileOverride {
        backend_profile_id: target_backend_profile_id.to_string(),
        provider,
        model: profile.model.clone(),
        effort: profile.effort.clone(),
        max_turns: profile.max_turns,
        temperature: profile.temperature,
    }))
}

enum ProviderQuotaEscalationResolution {
    Available(EscalationChainCandidate),
    FallbackQuotaWait {
        provider_family: String,
        wait: agent_retry_budget_ledger::ProviderFamilyQuotaWait,
    },
    None,
}

async fn resolve_provider_quota_escalation_candidate(
    pool: &SqlitePool,
    run_id: RunId,
    stage_id: &str,
    stage_execution_id: &str,
    agent_id: &str,
    backend_profile_id_override: Option<&str>,
    now: chrono::DateTime<chrono::Utc>,
) -> Result<ProviderQuotaEscalationResolution> {
    let Some(run) = db::repos::runs::find_by_id(pool, run_id).await? else {
        return Ok(ProviderQuotaEscalationResolution::None);
    };
    let Some(plan) = crate::command_handler::compile_run_plan_from_snapshot(&run)? else {
        return Ok(ProviderQuotaEscalationResolution::None);
    };
    if plan.escalation_policies.is_empty() {
        return Ok(ProviderQuotaEscalationResolution::None);
    }

    let backend_profile_id: Option<String> =
        backend_profile_id_override.map(String::from).or_else(|| {
            plan.states
                .get(stage_id)
                .and_then(|state| state.owner.backend_profile_id.clone())
        });
    let Some(resolved) = workflow::escalation_policy::resolve_policy_for_agent(
        &plan.escalation_policies,
        stage_id,
        agent_id,
        backend_profile_id.as_deref(),
    ) else {
        return Ok(ProviderQuotaEscalationResolution::None);
    };
    let Some(policy_snapshot) = plan
        .escalation_policies
        .iter()
        .find(|policy| policy.policy_id == resolved.policy_id)
    else {
        return Err(anyhow::anyhow!(
            "escalation_policy_resolution_internal_error: resolved policy {} is absent from frozen plan",
            resolved.policy_id
        ));
    };
    if !policy_snapshot
        .triggers
        .iter()
        .any(|trigger| trigger == "provider_quota_exhausted")
    {
        return Ok(ProviderQuotaEscalationResolution::None);
    }

    let mut first_fallback_wait: Option<(
        String,
        agent_retry_budget_ledger::ProviderFamilyQuotaWait,
    )> = None;
    for tier in &policy_snapshot.tiers {
        if tier.kind == "pause" {
            break;
        }
        if tier.kind != "backend_profile" {
            continue;
        }
        let Some(backend_override) = resolve_escalation_backend_profile_override(&run, tier)?
        else {
            continue;
        };
        let provider_family = ProviderFamily::canonicalize_known_alias(&backend_override.provider)
            .unwrap_or_else(|| backend_override.provider.clone());
        let candidate_wait = provider_quota_retry_wait_active(
            pool,
            &provider_family,
            backend_override.model.as_deref(),
            now,
        )
        .await?;
        if let Some(wait) = candidate_wait {
            first_fallback_wait.get_or_insert((provider_family, wait));
            continue;
        }

        let ledger = domain::escalation::EscalationLedger {
            id: uuid::Uuid::new_v4().to_string(),
            run_id,
            stage_id: stage_id.to_string(),
            stage_execution_id: Some(stage_execution_id.to_string()),
            agent_id: agent_id.to_string(),
            policy_id: resolved.policy_id.clone(),
            policy_hash: resolved.policy_hash.clone(),
            status_raw: "active".to_string(),
            current_tier_id: Some(tier.tier_id.clone()),
            current_tier_kind_raw: Some(tier.kind.clone()),
            chain_attempt_index: 0,
            trigger_raw: Some("provider_quota_exhausted".to_string()),
            pause_reason_raw: None,
            operator_action_hint: None,
            runbook_anchor: None,
            created_at: now,
            updated_at: now,
        };
        return Ok(ProviderQuotaEscalationResolution::Available((
            ledger,
            tier.tier_id.clone(),
            tier.kind.clone(),
            Some(backend_override),
        )));
    }

    if let Some((provider_family, wait)) = first_fallback_wait {
        Ok(ProviderQuotaEscalationResolution::FallbackQuotaWait {
            provider_family,
            wait,
        })
    } else {
        Ok(ProviderQuotaEscalationResolution::None)
    }
}

fn apply_escalation_backend_override(
    payload: &mut serde_json::Value,
    backend_override: &EscalationBackendProfileOverride,
) -> (String, Option<String>, String) {
    let provider = backend_override.provider.clone();
    let model = backend_override.model.clone();
    let backend_profile_id = backend_override.backend_profile_id.clone();
    payload["provider"] = serde_json::json!(provider.clone());
    payload["backend_profile_id"] = serde_json::json!(backend_profile_id.clone());
    match backend_override.model.as_deref() {
        Some(m) => payload["model"] = serde_json::json!(m),
        None => {
            if let Some(object) = payload.as_object_mut() {
                object.remove("model");
            }
        }
    }
    match backend_override.effort.as_deref() {
        Some(effort) => payload["effort"] = serde_json::json!(effort),
        None => {
            if let Some(object) = payload.as_object_mut() {
                object.remove("effort");
            }
        }
    }
    match backend_override.max_turns {
        Some(max_turns) => payload["max_turns"] = serde_json::json!(max_turns),
        None => {
            if let Some(object) = payload.as_object_mut() {
                object.remove("max_turns");
            }
        }
    }
    match backend_override.temperature {
        Some(temperature) => payload["temperature"] = serde_json::json!(temperature),
        None => {
            if let Some(object) = payload.as_object_mut() {
                object.remove("temperature");
            }
        }
    }
    (provider, model, backend_profile_id)
}

pub async fn claim_next_invoke_agent_with_start(
    pool: &SqlitePool,
) -> Result<Option<ClaimedInvokeAgentStart>> {
    Ok(claim_next_invoke_agent_with_start_internal(
        pool,
        &InvokeAgentCapacityConfig::unbounded(),
        None,
    )
    .await?
    .map(|(claimed, _)| claimed))
}

pub async fn claim_next_invoke_agent_with_start_with_capacity(
    pool: &SqlitePool,
    capacity: &InvokeAgentCapacityConfig,
) -> Result<Option<ClaimedInvokeAgentStart>> {
    Ok(
        claim_next_invoke_agent_with_start_internal(pool, capacity, None)
            .await?
            .map(|(claimed, _)| claimed),
    )
}

pub async fn has_capacity_eligible_pending_invoke_agent_for_start(
    pool: &SqlitePool,
    capacity: &InvokeAgentCapacityConfig,
) -> Result<bool> {
    let candidates =
        work_items::select_pending_invoke_agents_for_start(pool, chrono::Utc::now(), 128).await?;
    for item in candidates {
        if invoke_item_has_start_capacity(pool, &item, capacity).await? {
            return Ok(true);
        }
    }
    Ok(false)
}

async fn claim_next_invoke_agent_with_start_internal(
    pool: &SqlitePool,
    capacity: &InvokeAgentCapacityConfig,
    db_writer: Option<&DbWriter>,
) -> Result<Option<(ClaimedInvokeAgentStart, WorkItem)>> {
    let candidates =
        work_items::select_pending_invoke_agents_for_start(pool, chrono::Utc::now(), 128).await?;
    let mut ranked_candidates = Vec::with_capacity(candidates.len());
    for item in candidates {
        let last_served_at = if let Some(run_id) = item.run_id {
            scheduler::get_service_state(pool, "run", &run_id.to_string())
                .await?
                .and_then(|state| state.last_served_at)
        } else {
            None
        };
        ranked_candidates.push((last_served_at, item));
    }
    ranked_candidates.sort_by(|(left_last_served, left), (right_last_served, right)| {
        match (left_last_served, right_last_served) {
            (None, Some(_)) => std::cmp::Ordering::Less,
            (Some(_), None) => std::cmp::Ordering::Greater,
            (Some(left_at), Some(right_at)) if left_at != right_at => left_at.cmp(right_at),
            _ => left
                .scheduled_at
                .cmp(&right.scheduled_at)
                .then_with(|| left.created_at.cmp(&right.created_at))
                .then_with(|| left.id.cmp(&right.id)),
        }
    });

    for (_, item) in ranked_candidates {
        let (item, quota_escalation_candidate) =
            prepare_pending_invoke_for_provider_quota_escalation(pool, item).await?;
        if !invoke_item_has_start_capacity(pool, &item, capacity).await? {
            continue;
        }
        if let Some(claimed) = claim_invoke_agent_work_item_with_start(
            pool,
            item,
            db_writer,
            quota_escalation_candidate,
        )
        .await?
        {
            if let Some(run_id) = claimed.1.run_id {
                let now = chrono::Utc::now();
                scheduler::upsert_service_state(
                    pool,
                    &scheduler::SchedulerServiceState {
                        scope: "run".into(),
                        scope_id: run_id.to_string(),
                        last_served_at: Some(now),
                        last_claimed_work_item_id: Some(claimed.0.work_item_id.clone()),
                        updated_at: now,
                    },
                )
                .await?;
            }
            scheduler::refresh_queue_summaries(
                pool,
                &scheduler_capacity_config_from_start_capacity(capacity),
            )
            .await?;
            return Ok(Some(claimed));
        }
    }
    Ok(None)
}

async fn prepare_pending_invoke_for_provider_quota_escalation(
    pool: &SqlitePool,
    item: WorkItem,
) -> Result<(WorkItem, Option<EscalationChainCandidate>)> {
    let mut payload: serde_json::Value = serde_json::from_str(&item.payload_json)?;
    let provider = payload
        .get("provider")
        .and_then(|value| value.as_str())
        .unwrap_or_default();
    if provider.is_empty() {
        return Ok((item, None));
    }
    let provider_family =
        ProviderFamily::canonicalize_known_alias(provider).unwrap_or_else(|| provider.to_string());
    let model = payload.get("model").and_then(|value| value.as_str());
    let now = chrono::Utc::now();
    let Some(wait) = provider_quota_retry_wait_active(pool, &provider_family, model, now).await?
    else {
        return Ok((item, None));
    };

    let Some(stage_execution_id) = payload
        .get("stage_execution_id")
        .and_then(|value| value.as_str())
        .and_then(|value| value.parse().ok())
    else {
        record_provider_quota_wait_on_pending_item(pool, &item, &provider_family, &wait).await?;
        return Ok((item, None));
    };
    if let Some(consumed) =
        agent_retry_budget_ledger::consume_active_provider_family_quota_for_retry_target(
            pool,
            stage_execution_id,
            &provider_family,
            model,
            now,
        )
        .await?
    {
        info!(
            work_item_id = %item.id,
            provider_family = %provider_family,
            target_stage_execution_id = %stage_execution_id,
            source_command_journal_id = %consumed.source_command_journal_id,
            consumed_count = consumed.consumed_count,
            "Operator retry consumed active provider-family quota wait"
        );
        return Ok((item, None));
    }

    let Some(run_id) = item.run_id else {
        record_provider_quota_wait_on_pending_item(pool, &item, &provider_family, &wait).await?;
        return Ok((item, None));
    };
    let stage_id = payload
        .get("stage_id")
        .and_then(|value| value.as_str())
        .unwrap_or_default()
        .to_string();
    if stage_id.is_empty() {
        record_provider_quota_wait_on_pending_item(pool, &item, &provider_family, &wait).await?;
        return Ok((item, None));
    }
    let agent_id = payload
        .get("agent_id")
        .and_then(|value| value.as_str())
        .unwrap_or(&stage_id)
        .to_string();
    let backend_profile_id = payload
        .get("backend_profile_id")
        .and_then(|value| value.as_str())
        .map(String::from);

    match resolve_provider_quota_escalation_candidate(
        pool,
        run_id,
        &stage_id,
        &stage_execution_id.to_string(),
        &agent_id,
        backend_profile_id.as_deref(),
        now,
    )
    .await?
    {
        ProviderQuotaEscalationResolution::Available(candidate) => {
            if let Some(backend_override) = candidate.3.as_ref() {
                let (fallback_provider, fallback_model, fallback_backend_profile_id) =
                    apply_escalation_backend_override(&mut payload, backend_override);
                payload["escalation_trigger_raw"] = serde_json::json!("provider_quota_exhausted");
                let payload_json = serde_json::to_string(&payload)?;
                let updated = sqlx::query(
                    r#"UPDATE work_items
                       SET payload_json = ?1, last_error = NULL
                       WHERE id = ?2 AND status = ?3"#,
                )
                .bind(&payload_json)
                .bind(&item.id)
                .bind(WorkItemStatus::Pending.to_string())
                .execute(pool)
                .await?
                .rows_affected();
                if updated == 0 {
                    return Ok((item, None));
                }
                info!(
                    work_item_id = %item.id,
                    blocked_provider_family = %provider_family,
                    fallback_provider = %fallback_provider,
                    fallback_model = fallback_model.as_deref().unwrap_or("none"),
                    fallback_backend_profile_id = %fallback_backend_profile_id,
                    "Provider quota hold resolved by escalation fallback backend"
                );
                let mut updated_item = item;
                updated_item.payload_json = payload_json;
                updated_item.last_error = None;
                Ok((updated_item, Some(candidate)))
            } else {
                record_provider_quota_wait_on_pending_item(pool, &item, &provider_family, &wait)
                    .await?;
                Ok((item, None))
            }
        }
        ProviderQuotaEscalationResolution::FallbackQuotaWait {
            provider_family: fallback_provider_family,
            wait: fallback_wait,
        } => {
            record_provider_quota_wait_on_pending_item(
                pool,
                &item,
                &fallback_provider_family,
                &fallback_wait,
            )
            .await?;
            Ok((item, None))
        }
        ProviderQuotaEscalationResolution::None => {
            record_provider_quota_wait_on_pending_item(pool, &item, &provider_family, &wait)
                .await?;
            Ok((item, None))
        }
    }
}

async fn invoke_item_has_start_capacity(
    pool: &SqlitePool,
    item: &WorkItem,
    capacity: &InvokeAgentCapacityConfig,
) -> Result<bool> {
    let payload: serde_json::Value = serde_json::from_str(&item.payload_json)?;
    let provider = payload
        .get("provider")
        .and_then(|value| value.as_str())
        .unwrap_or_default();
    if provider.is_empty() {
        return Ok(false);
    }
    if invoke_payload_requires_xcode_mcp(&payload) {
        let active_xcode = running_xcode_mcp_invoke_agent_count(pool).await?;
        if active_xcode as usize >= capacity.max_active_xcode_mcp {
            return Ok(false);
        }
    }
    let provider_family =
        ProviderFamily::canonicalize_known_alias(provider).unwrap_or_else(|| provider.to_string());
    let model = payload.get("model").and_then(|value| value.as_str());
    if let Some(wait) =
        provider_quota_retry_wait_active(pool, &provider_family, model, chrono::Utc::now()).await?
    {
        let stage_execution_id = payload
            .get("stage_execution_id")
            .and_then(|value| value.as_str())
            .and_then(|value| value.parse().ok());
        if let Some(stage_execution_id) = stage_execution_id {
            if let Some(consumed) =
                agent_retry_budget_ledger::consume_active_provider_family_quota_for_retry_target(
                    pool,
                    stage_execution_id,
                    &provider_family,
                    model,
                    chrono::Utc::now(),
                )
                .await?
            {
                info!(
                    work_item_id = %item.id,
                    provider_family = %provider_family,
                    target_stage_execution_id = %stage_execution_id,
                    source_command_journal_id = %consumed.source_command_journal_id,
                    consumed_count = consumed.consumed_count,
                    "Operator retry consumed active provider-family quota wait"
                );
            } else {
                record_provider_quota_wait_on_pending_item(pool, item, &provider_family, &wait)
                    .await?;
                return Ok(false);
            }
        } else {
            record_provider_quota_wait_on_pending_item(pool, item, &provider_family, &wait).await?;
            return Ok(false);
        }
    }

    let running_status = AgentStatus::Running.to_string();
    let total_active: i64 = sqlx::query_scalar(
        r#"SELECT COUNT(*)
           FROM agent_executions ae
           WHERE ae.status = ?1"#,
    )
    .bind(&running_status)
    .fetch_one(pool)
    .await?;
    if total_active as usize >= capacity.max_active_total {
        return Ok(false);
    }

    if let Some(run_id) = item.run_id {
        let run_active: i64 = sqlx::query_scalar(
            r#"SELECT COUNT(*)
               FROM agent_executions ae
               INNER JOIN stage_executions se ON se.id = ae.stage_execution_id
               WHERE ae.status = ?1 AND se.run_id = ?2"#,
        )
        .bind(&running_status)
        .bind(run_id.to_string())
        .fetch_one(pool)
        .await?;
        if run_active as usize >= capacity.max_active_per_run {
            return Ok(false);
        }
    }

    if let Some(provider_cap) = capacity.provider_caps.get(&provider_family) {
        let provider_active: i64 = sqlx::query_scalar(
            r#"SELECT COUNT(*)
               FROM agent_executions ae
               WHERE ae.status = ?1 AND COALESCE(ae.provider_family, ae.provider) = ?2"#,
        )
        .bind(&running_status)
        .bind(&provider_family)
        .fetch_one(pool)
        .await?;
        if provider_active as usize >= *provider_cap {
            return Ok(false);
        }
    }

    Ok(true)
}

async fn provider_quota_retry_wait_active(
    pool: &SqlitePool,
    provider_family: &str,
    model: Option<&str>,
    now: chrono::DateTime<chrono::Utc>,
) -> Result<Option<agent_retry_budget_ledger::ProviderFamilyQuotaWait>> {
    agent_retry_budget_ledger::active_provider_family_quota_wait(pool, provider_family, model, now)
        .await
}

async fn record_provider_quota_wait_on_pending_item(
    pool: &SqlitePool,
    item: &WorkItem,
    provider_family: &str,
    wait: &agent_retry_budget_ledger::ProviderFamilyQuotaWait,
) -> Result<()> {
    let reason = format!(
        "provider_quota_wait: provider_family={}; retry_after={}; blocking_ledger_id={}; blocking_run_id={}; blocking_agent_execution_id={}",
        provider_family,
        wait.retry_after.to_rfc3339(),
        wait.ledger_id,
        wait.run_id,
        wait.agent_execution_id
    );
    if item.last_error.as_deref() == Some(reason.as_str()) {
        return Ok(());
    }
    work_items::record_pending_invoke_agent_wait_reason(pool, &item.id, &reason).await?;
    Ok(())
}

fn invoke_payload_requires_xcode_mcp(payload: &serde_json::Value) -> bool {
    payload
        .get("xcode_broker_required")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false)
        || payload
            .get("xcode_shim_injection_signal")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false)
        || payload
            .get("requires_xcode_host_execution")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false)
        || payload
            .get("requested_mcp_server_ids")
            .and_then(serde_json::Value::as_array)
            .is_some_and(|servers| {
                servers
                    .iter()
                    .filter_map(serde_json::Value::as_str)
                    .any(|server| server == "xcode" || server == "xcode_broker")
            })
}

async fn running_xcode_mcp_invoke_agent_count(pool: &SqlitePool) -> Result<i64> {
    let rows = sqlx::query(
        r#"SELECT payload_json
           FROM work_items
           WHERE kind = ?1 AND status = ?2"#,
    )
    .bind(WorkItemKind::InvokeAgent.to_string())
    .bind(WorkItemStatus::Running.to_string())
    .fetch_all(pool)
    .await
    .context("load running InvokeAgent items for Xcode MCP capacity")?;

    Ok(rows
        .iter()
        .filter_map(|row| {
            let payload_json: String = row.get("payload_json");
            serde_json::from_str::<serde_json::Value>(&payload_json).ok()
        })
        .filter(invoke_payload_requires_xcode_mcp)
        .count() as i64)
}

fn scheduler_capacity_config_from_start_capacity(
    capacity: &InvokeAgentCapacityConfig,
) -> domain::provider::InvokeAgentCapacityConfig {
    let provider_caps = capacity
        .provider_caps
        .iter()
        .filter_map(|(provider, cap)| {
            ProviderFamily::resolve(provider)
                .ok()
                .map(|family| (family, *cap))
        })
        .collect();
    domain::provider::InvokeAgentCapacityConfig {
        global_active_agent_executions: capacity.max_active_total,
        per_run_active_agent_executions: capacity.max_active_per_run,
        xcode_mcp_active_invocations: capacity.max_active_xcode_mcp,
        provider_caps,
    }
}

async fn claim_invoke_agent_work_item_with_start(
    pool: &SqlitePool,
    item: WorkItem,
    db_writer: Option<&DbWriter>,
    pre_resolved_escalation_candidate: Option<EscalationChainCandidate>,
) -> Result<Option<(ClaimedInvokeAgentStart, WorkItem)>> {
    let shared_writer;
    let writer = if let Some(writer) = db_writer {
        writer
    } else {
        shared_writer = db::writer::shared_writer_for(pool)
            .await
            .ok_or_else(|| anyhow::anyhow!("P075 shared DbWriter is not registered"))?;
        shared_writer.as_ref()
    };
    let mut payload: serde_json::Value = serde_json::from_str(&item.payload_json)?;
    if !payload
        .as_object()
        .is_some_and(|object| object.contains_key("session_reuse_scope"))
    {
        work_items::fail(
            pool,
            &item.id,
            "InvokeAgent payload missing session_reuse_scope; refusing legacy sessionless ACP fallback",
        )
        .await?;
        return Ok(None);
    }

    let session_reuse_scope = payload
        .get("session_reuse_scope")
        .and_then(|value| value.as_str())
        .map(String::from);
    let session_family_id = payload
        .get("session_family_id")
        .and_then(|value| value.as_str())
        .map(String::from);
    let declared_outputs_require_session_generation = payload
        .get("declared_outputs")
        .and_then(|value| value.as_array())
        .is_some_and(|outputs| !outputs.is_empty());
    let requires_invocation_generation =
        session_reuse_scope.is_some() || declared_outputs_require_session_generation;
    let mut claim_payload_compat_changed = false;
    if let Some(run_id) = item.run_id {
        let run_id_str = run_id.to_string();
        if payload.get("run_id").and_then(|value| value.as_str()) != Some(run_id_str.as_str()) {
            payload["run_id"] = serde_json::json!(run_id_str);
            claim_payload_compat_changed = true;
        }
    }

    if let Some(existing) = payload.get("p058_claimed") {
        let mut claimed = claimed_invoke_agent_start_from_payload(&item, existing)?;
        let mut running_item = item;
        running_item.status = WorkItemStatus::Running;
        running_item.attempt_count += 1;
        if !requires_invocation_generation && claimed.session_generation_id.is_some() {
            claimed.session_generation_id = None;
            if let Some(claimed_object) = payload
                .get_mut("p058_claimed")
                .and_then(|value| value.as_object_mut())
            {
                claimed_object.remove("session_generation_id");
                claimed_object.remove("session_policy_decision");
            }
            let payload_json = serde_json::to_string(&payload)?;
            update_invoke_work_item_claimed_payload_and_running(
                writer,
                &running_item.id,
                &payload_json,
            )
            .await?;
            agent_executions::update_session_policy(
                pool,
                claimed.agent_execution_id,
                None,
                None,
                None,
                None,
                None,
                None,
            )
            .await?;
            artifact_contracts::update_source_generation_claim_session(
                pool,
                &claimed.artifact_claim_key,
                None,
            )
            .await?;
            running_item.payload_json = payload_json;
        } else if claim_payload_compat_changed {
            let payload_json = serde_json::to_string(&payload)?;
            update_invoke_work_item_claimed_payload_and_running(
                writer,
                &running_item.id,
                &payload_json,
            )
            .await?;
            running_item.payload_json = payload_json;
        } else {
            mark_invoke_work_item_running(writer, &running_item.id).await?;
        }
        return Ok(Some((claimed, running_item)));
    }

    let run_id = item
        .run_id
        .ok_or_else(|| anyhow::anyhow!("InvokeAgent work item missing run_id"))?;
    let stage_execution_id: domain::ids::StageExecutionId = payload
        .get("stage_execution_id")
        .and_then(|value| value.as_str())
        .ok_or_else(|| anyhow::anyhow!("InvokeAgent payload missing stage_execution_id"))?
        .parse()
        .map_err(|error| anyhow::anyhow!("{error}"))?;
    let stage_id = payload
        .get("stage_id")
        .and_then(|value| value.as_str())
        .ok_or_else(|| anyhow::anyhow!("InvokeAgent payload missing stage_id"))?
        .to_string();
    let agent_id = payload
        .get("agent_id")
        .and_then(|value| value.as_str())
        .unwrap_or(&stage_id)
        .to_string();
    refresh_targeted_p058_retry_escalation_context(
        pool,
        &mut payload,
        run_id,
        &stage_id,
        &agent_id,
    )
    .await?;
    let task_name = payload
        .get("task_name")
        .and_then(|value| value.as_str())
        .unwrap_or(&stage_id)
        .to_string();
    let initial_backend_profile_id = payload
        .get("backend_profile_id")
        .and_then(|value| value.as_str())
        .map(String::from);
    let now = chrono::Utc::now();
    let agent_execution_id = domain::ids::AgentExecutionId::new();
    let session_generation_id =
        requires_invocation_generation.then(|| uuid::Uuid::new_v4().to_string());
    let owner_execution_lineage_id = stage_execution_id.to_string();
    let run_id_str = run_id.to_string();
    let invocation_owner_key = invocation_owner_key(&InvocationOwnerKeyInput {
        run_id: &run_id_str,
        agent_id: &agent_id,
        stage_lineage_id: &stage_id,
        task_name: &task_name,
        owner_execution_lineage_id: &owner_execution_lineage_id,
    });

    let esc_candidate = if pre_resolved_escalation_candidate.is_some() {
        pre_resolved_escalation_candidate
    } else if let Some(candidate) =
        resolve_targeted_p058_retry_candidate(pool, &payload, run_id, &stage_id, &agent_id).await?
    {
        Some(candidate)
    } else {
        resolve_escalation_chain_candidate(
            pool,
            run_id,
            &stage_id,
            &stage_execution_id.to_string(),
            &agent_id,
            initial_backend_profile_id.as_deref(),
        )
        .await
        .with_context(|| {
            format!("P058 escalation chain resolution failed for run={run_id} stage={stage_id}")
        })?
    };

    if let Some(candidate) = esc_candidate.as_ref() {
        if let Some(backend_override) = candidate.3.as_ref() {
            let (fallback_provider, fallback_model, fallback_backend_profile_id) =
                apply_escalation_backend_override(&mut payload, backend_override);
            info!(
                work_item_id = %item.id,
                escalation_ledger_id = %candidate.0.id,
                escalation_tier_id = %candidate.1,
                fallback_provider = %fallback_provider,
                fallback_model = fallback_model.as_deref().unwrap_or("none"),
                fallback_backend_profile_id = %fallback_backend_profile_id,
                "P058 escalation retry applied frozen backend profile"
            );
        }
    }
    let provider = payload
        .get("provider")
        .and_then(|value| value.as_str())
        .ok_or_else(|| anyhow::anyhow!("InvokeAgent payload missing provider"))?
        .to_string();
    let model = payload
        .get("model")
        .and_then(|value| value.as_str())
        .map(String::from);
    let payload_backend_profile_id = payload
        .get("backend_profile_id")
        .and_then(|value| value.as_str())
        .map(String::from);

    let artifact_claim_key = domain::artifact_contracts::ArtifactSourceGenerationClaimKey {
        run_id,
        owner_kind: domain::mediation::OwnerKind::StageExecution,
        owner_id: stage_execution_id.to_string(),
        stage_execution_id: Some(stage_execution_id),
        agent_execution_id,
        source_work_item_id: item.id.clone(),
    };
    let claimed = ClaimedInvokeAgentStart {
        work_item_id: item.id.clone(),
        source_work_item_id: item.id.clone(),
        run_id,
        stage_execution_id,
        agent_execution_id,
        session_generation_id,
        artifact_claim_key,
    };
    let mut claimed_payload = serde_json::json!({
        "agent_execution_id": claimed.agent_execution_id.to_string(),
        "artifact_claim_key": claimed.artifact_claim_key,
    });
    if let Some(session_generation_id) = claimed.session_generation_id.as_deref() {
        claimed_payload["session_generation_id"] = serde_json::json!(session_generation_id);
        claimed_payload["session_policy_decision"] = serde_json::json!({
            "generation": {
                "id": session_generation_id
            }
        });
    }
    payload["p058_claimed"] = claimed_payload;
    let payload_json = serde_json::to_string(&payload)?;

    let mut tx = writer
        .begin_immediate_transaction(
            class_a_operation(
                "executor.claim_invoke_agent_work_item_with_start",
                WriteLane::CriticalBarrier,
                format!(
                    "executor.claim_invoke_agent_work_item_with_start:{}",
                    item.id
                ),
            ),
            "executor.claim_invoke_agent_work_item_with_start",
        )
        .await?;
    let updated = sqlx::query(
        "UPDATE work_items SET payload_json = ?1, status = ?2, started_at = ?3, failed_at = NULL, last_error = NULL, attempt_count = attempt_count + 1 WHERE id = ?4 AND status = ?5",
    )
    .bind(&payload_json)
    .bind(WorkItemStatus::Running.to_string())
    .bind(now.to_rfc3339())
    .bind(&item.id)
    .bind(WorkItemStatus::Pending.to_string())
    .execute(&mut **tx)
    .await?
    .rows_affected();
    if updated == 0 {
        return Ok(None);
    }

    let (esc_policy_id, esc_policy_hash, esc_ledger_id, esc_tier_id, esc_tier_kind_raw) =
        if let Some(ref candidate) = esc_candidate {
            match escalation_repo::insert_or_ignore_ledger_tx(&mut tx, &candidate.0).await {
                Ok(ledger_id) => (
                    Some(candidate.0.policy_id.clone()),
                    Some(candidate.0.policy_hash.clone()),
                    Some(ledger_id),
                    Some(candidate.1.clone()),
                    Some(candidate.2.clone()),
                ),
                Err(error) => {
                    if let Some(drift) =
                        error.downcast_ref::<escalation_repo::EscalationPolicyDrift>()
                    {
                        let ledger_id = drift.ledger_id.clone();
                        drop(tx);
                        escalation_repo::open_drift_pause(pool, &ledger_id).await?;
                        return Ok(None);
                    }
                    return Err(error);
                }
            }
        } else {
            (None, None, None, None, None)
        };
    let esc_trigger_raw = esc_candidate
        .as_ref()
        .and_then(|candidate| candidate.0.trigger_raw.clone());

    agent_executions::insert_tx(
        &mut tx,
        &domain::agent::AgentExecution {
            id: agent_execution_id,
            stage_execution_id: Some(stage_execution_id),
            agent_id,
            provider: provider.clone(),
            model,
            status: AgentStatus::Running,
            started_at: now,
            completed_at: None,
            owner_execution_lineage_id: Some(owner_execution_lineage_id),
            session_lineage_id: claimed.session_generation_id.clone(),
            session_generation_id: claimed.session_generation_id.clone(),
            rehydrated_from_checkpoint_artifact_id: None,
            invocation_owner_key: Some(invocation_owner_key),
            session_reuse_scope,
            session_family_id,
            session_reuse_disposition: claimed
                .session_generation_id
                .as_ref()
                .map(|_| "fresh".into()),
            session_reset_reason: None,
            backend_profile_id: payload_backend_profile_id,
            requested_mcp_extensions_json: None,
            predicted_mcp_extensions_json: None,
            predicted_mcp_runtime_ids_json: None,
            actual_mcp_extensions_json: None,
            actual_mcp_runtime_ids_json: None,
            denied_mcp_extensions_json: None,
            mcp_blocking_issues_json: None,
            actual_mcp_observation_json: None,
            actual_xcode_runtime_observation_json: None,
            mcp_session_startup_latency_ms: None,
            owner_kind: Some("stage_execution".to_string()),
            owner_id: Some(stage_execution_id.to_string()),
            lead_mediation_record_id: None,
            origin_stage_execution_id: None,
            total_cost_cents: None,
            input_tokens: None,
            output_tokens: None,
            cached_input_tokens: None,
            transcript_artifact_id: None,
            actual_toolchain_mapping_diagnostics_json: None,
            escalation_policy_id: esc_policy_id.clone(),
            escalation_policy_hash: esc_policy_hash,
            escalation_tier_id: esc_tier_id.clone(),
            escalation_tier_kind_raw: esc_tier_kind_raw.clone(),
            escalation_trigger_raw: esc_trigger_raw.clone(),
            escalation_digest_version: None,
            escalation_ledger_id: esc_ledger_id.clone(),
        },
    )
    .await?;

    if let (Some(ledger_id), Some(tier_id), Some(tier_kind_raw)) =
        (&esc_ledger_id, &esc_tier_id, &esc_tier_kind_raw)
    {
        let tier_attempt_index =
            escalation_repo::next_tier_attempt_index_tx(&mut tx, ledger_id, tier_id).await?;
        escalation_repo::insert_execution_metadata_tx(
            &mut tx,
            &domain::escalation::EscalationExecutionMetadata {
                agent_execution_id,
                escalation_ledger_id: ledger_id.clone(),
                tier_id: tier_id.clone(),
                tier_kind_raw: tier_kind_raw.clone(),
                tier_attempt_index,
                trigger_raw: esc_trigger_raw.clone(),
                digest_version: None,
                capacity_probe_counter: 0,
                created_at: now,
                updated_at: now,
                would_select_tier_id: None,
                would_select_trigger_raw: None,
                would_select_decision_json: None,
            },
        )
        .await?;
    }

    let mut facts =
        domain::agent::AgentExecutionRuntimeFacts::defaults_for(agent_execution_id, now);
    facts.session_reuse_reason = Some("legacy_unknown".into());
    agent_execution_runtime_facts::upsert_tx(&mut tx, &facts).await?;

    artifact_contracts::insert_source_generation_claim_tx(
        &mut tx,
        domain::artifact_contracts::ArtifactSourceGenerationClaim {
            key: claimed.artifact_claim_key.clone(),
            current_session_generation_id: claimed.session_generation_id.clone(),
            claim_state: domain::agent::ArtifactSourceClaimState::Active,
            superseding_work_item_id: None,
            superseded_by_agent_execution_id: None,
            supersession_journal_id: None,
            superseded_at: None,
            closed_at: None,
            created_at: now,
            updated_at: now,
        },
    )
    .await?;
    artifact_contracts::finalize_pending_retry_supersession_tx(
        &mut tx,
        &item.id,
        claimed.agent_execution_id,
    )
    .await?;
    tx.commit().await?;

    let mut running_item = item;
    running_item.status = WorkItemStatus::Running;
    running_item.payload_json = payload_json;
    running_item.attempt_count += 1;
    Ok(Some((claimed, running_item)))
}

fn claimed_invoke_agent_start_from_payload(
    item: &WorkItem,
    claimed: &serde_json::Value,
) -> Result<ClaimedInvokeAgentStart> {
    let artifact_claim_key: domain::artifact_contracts::ArtifactSourceGenerationClaimKey =
        serde_json::from_value(
            claimed
                .get("artifact_claim_key")
                .cloned()
                .ok_or_else(|| anyhow::anyhow!("p058_claimed missing artifact_claim_key"))?,
        )?;
    let agent_execution_id: domain::ids::AgentExecutionId = claimed
        .get("agent_execution_id")
        .and_then(|value| value.as_str())
        .ok_or_else(|| anyhow::anyhow!("p058_claimed missing agent_execution_id"))?
        .parse()
        .map_err(|error| anyhow::anyhow!("{error}"))?;
    let session_generation_id = claimed
        .pointer("/session_policy_decision/generation/id")
        .or_else(|| claimed.get("session_generation_id"))
        .and_then(|value| value.as_str())
        .map(String::from);
    Ok(ClaimedInvokeAgentStart {
        work_item_id: item.id.clone(),
        source_work_item_id: artifact_claim_key.source_work_item_id.clone(),
        run_id: artifact_claim_key.run_id,
        stage_execution_id: artifact_claim_key.stage_execution_id.ok_or_else(|| {
            anyhow::anyhow!("preclaimed InvokeAgent start requires stage-owned artifact claim")
        })?,
        agent_execution_id,
        session_generation_id,
        artifact_claim_key,
    })
}

fn claimed_agent_execution_id_from_invoke_item(
    item: &WorkItem,
) -> Option<domain::ids::AgentExecutionId> {
    let payload: serde_json::Value = serde_json::from_str(&item.payload_json).ok()?;
    payload
        .get("p058_claimed")
        .and_then(|claimed| claimed.get("agent_execution_id"))
        .and_then(|value| value.as_str())
        .and_then(|value| value.parse().ok())
}

async fn mark_invoke_work_item_running(db_writer: &DbWriter, work_item_id: &str) -> Result<()> {
    let now = chrono::Utc::now().to_rfc3339();
    let mut tx = db_writer
        .begin_immediate_transaction(
            class_a_operation(
                "executor.mark_invoke_work_item_running",
                WriteLane::CriticalBarrier,
                format!("executor.mark_invoke_work_item_running:{work_item_id}"),
            ),
            "executor.mark_invoke_work_item_running",
        )
        .await?;
    let updated = sqlx::query(
        "UPDATE work_items SET status = ?1, started_at = ?2, failed_at = NULL, last_error = NULL, attempt_count = attempt_count + 1 WHERE id = ?3 AND status = ?4",
    )
    .bind(WorkItemStatus::Running.to_string())
    .bind(now)
    .bind(work_item_id)
    .bind(WorkItemStatus::Pending.to_string())
    .execute(&mut **tx)
    .await?
    .rows_affected();
    if updated != 1 {
        anyhow::bail!("claim/start CAS failed for InvokeAgent work item {work_item_id}");
    }
    tx.commit().await?;
    Ok(())
}

async fn update_invoke_work_item_claimed_payload_and_running(
    db_writer: &DbWriter,
    work_item_id: &str,
    payload_json: &str,
) -> Result<()> {
    let now = chrono::Utc::now().to_rfc3339();
    let mut tx = db_writer
        .begin_immediate_transaction(
            class_a_operation(
                "executor.update_invoke_work_item_claimed_payload_and_running",
                WriteLane::CriticalBarrier,
                format!(
                    "executor.update_invoke_work_item_claimed_payload_and_running:{work_item_id}"
                ),
            ),
            "executor.update_invoke_work_item_claimed_payload_and_running",
        )
        .await?;
    let updated = sqlx::query(
        "UPDATE work_items SET payload_json = ?1, status = ?2, started_at = ?3, failed_at = NULL, last_error = NULL, attempt_count = attempt_count + 1 WHERE id = ?4 AND status = ?5",
    )
    .bind(payload_json)
    .bind(WorkItemStatus::Running.to_string())
    .bind(now)
    .bind(work_item_id)
    .bind(WorkItemStatus::Pending.to_string())
    .execute(&mut **tx)
    .await?
    .rows_affected();
    if updated != 1 {
        anyhow::bail!("claim/start CAS failed for InvokeAgent work item {work_item_id}");
    }
    tx.commit().await?;
    Ok(())
}

pub struct BackgroundExecutor {
    pool: SqlitePool,
    work_queue: WorkQueue,
    orchestrator: Arc<Orchestrator>,
    acp: Arc<AcpRuntimeManager>,
    events: EventSender,
    steward_runtime_inputs: Option<Arc<crate::steward::config::StewardRuntimeInputs>>,
    db_writer: Arc<DbWriter>,
    terminal_invoke_recovery_last_sweep: Arc<Mutex<Option<Instant>>>,
    continuation_readback: crate::run_carry_forward::readback::ReadbackConfig,
}

struct BackgroundStewardAgentExecutor {
    acp: Arc<AcpRuntimeManager>,
    runtime_inputs: Arc<crate::steward::config::StewardRuntimeInputs>,
}

#[async_trait::async_trait]
impl crate::steward::service::StewardAgentExecutor for BackgroundStewardAgentExecutor {
    async fn run_steward_agent(
        &self,
        invocation: crate::steward::service::StewardAgentInvocation,
    ) -> Result<()> {
        let catalog = workflow::catalog::load(
            self.runtime_inputs
                .agent_catalog_path
                .to_string_lossy()
                .as_ref(),
        )?;
        let agent = catalog
            .agents
            .as_ref()
            .and_then(|agents| agents.iter().find(|agent| agent.id == invocation.agent_id))
            .ok_or_else(|| {
                anyhow::anyhow!(
                    "Steward agent '{}' not found in active catalog {}",
                    invocation.agent_id,
                    self.runtime_inputs.agent_catalog_path.display()
                )
            })?;
        let profiles = catalog
            .backend_profiles
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("Active catalog has no backend_profiles"))?;
        let profile = profiles.get(&agent.backend_profile).ok_or_else(|| {
            anyhow::anyhow!(
                "Steward agent '{}' references unknown backend_profile '{}'",
                agent.id,
                agent.backend_profile
            )
        })?;
        let provider = normalize_steward_provider(&profile.provider);
        let requested_mcp_server_ids = profile.mcp.clone().unwrap_or_default();
        let mcp_resolution = crate::mcp::resolve_mcp_servers(
            &requested_mcp_server_ids,
            Some(&agent.backend_profile),
            &provider,
        );
        if !mcp_resolution.report.blocking_issues.is_empty() {
            anyhow::bail!(
                "Steward agent '{}' MCP resolution failed: {}",
                agent.id,
                serde_json::to_string(&mcp_resolution.report.blocking_issues)?
            );
        }

        let expected_output_paths =
            steward_expected_output_paths(&catalog, agent, &invocation.chainworks_meta_root);
        let prompt =
            build_steward_agent_prompt(&catalog, agent, &invocation, &expected_output_paths);
        let result = self
            .acp
            .execute(acp::ExecutionRequest {
                agent_execution_id: None,
                run_id: RunId::new(),
                stage_execution_id: None,
                stage_id: format!("steward_{}", agent.id),
                attempt_number: 1,
                agent_id: agent.id.clone(),
                provider,
                model: profile.model.clone(),
                effort: profile.effort.clone(),
                workspace_root: invocation
                    .chainworks_meta_root
                    .to_string_lossy()
                    .into_owned(),
                prompt,
                worktree_root: None,
                worktree_write_enabled: false,
                worktree_strategy: None,
                expected_output_paths,
                expected_outputs: Vec::new(),
                keep_session_alive: false,
                reuse_existing_session: false,
                session_generation_id: None,
                provider_session_id: None,
                provider_runtime_home: None,
                mcp_servers: mcp_resolution.payloads,
                chainworks_meta_root: Some(
                    invocation
                        .chainworks_meta_root
                        .to_string_lossy()
                        .into_owned(),
                ),
                legacy_broad_discovery_policy:
                    domain::discovery::LegacyBroadDiscoveryPolicy::Disabled,
                xcode_shim_injection_signal: false,
                requires_xcode_host_execution: false,
                owner_kind: "stage_execution".to_string(),
                owner_id: None,
                origin_stage_id: None,
                origin_stage_execution_id: None,
                mediation_record_id: None,
                toolchain_home: None,
                toolchain_go_scope_enabled: false,
                approved_metadata_root: None,
                p079_repair_canonical_paths: None,
                input_manifest: None,
            })
            .await?;
        if result.status != AgentStatus::Completed {
            anyhow::bail!(
                "Steward agent '{}' finished with status {}",
                agent.id,
                result.status
            );
        }
        Ok(())
    }
}

fn p086_continuation_response_hash(
    continuation_id: &str,
    terminal_status: &str,
    failure_reason: Option<&str>,
) -> String {
    let payload = serde_json::json!({
        "schema_version": "continuation_response_snapshot_v1",
        "continuation_id": continuation_id,
        "terminal_status": terminal_status,
        "failure_reason": failure_reason,
    });
    format!("{:x}", Sha256::digest(payload.to_string().as_bytes()))
}

struct P086ResurrectionLaunchObserver {
    pool: SqlitePool,
    continuation_id: String,
    worker_pid: i64,
    daemon_generation_id: String,
}

#[async_trait::async_trait]
impl acp::adapters::AcpLaunchObserver for P086ResurrectionLaunchObserver {
    async fn provider_process_launched(
        &self,
        process: acp::adapters::AcpLaunchedProcess,
    ) -> anyhow::Result<()> {
        let process_uid = unsafe { libc::getuid() } as i64;
        db::repos::agent_work_continuations::set_supervised_worker_provider_process(
            &self.pool,
            &self.continuation_id,
            self.worker_pid,
            &self.daemon_generation_id,
            process.child_pid as i64,
            process.process_group_id as i64,
            process_uid,
        )
        .await?;
        db::repos::agent_work_continuations::update_resurrection_phase(
            &self.pool,
            &self.continuation_id,
            ResurrectionPhase::Launched,
            None,
        )
        .await?;
        db::repos::agent_work_continuations::update_resurrection_phase(
            &self.pool,
            &self.continuation_id,
            ResurrectionPhase::Attaching,
            None,
        )
        .await?;
        Ok(())
    }
}

/// Invocation-local bytes generated from SQLite truth, never from a provider file.
/// The frozen mission still contains legacy `run_state` output declarations.
struct GeneratedRunStateOutput {
    target_path: String,
    bytes: Result<Vec<u8>>,
}

async fn generate_declared_run_state_output(
    pool: &SqlitePool,
    run: &domain::run::Run,
    expected_outputs: &[ExpectedOutputSpec],
) -> Option<GeneratedRunStateOutput> {
    let spec = expected_outputs
        .iter()
        .find(|spec| crate::contracts::is_control_plane_run_state_spec(spec))?;
    let bytes = async {
        // Rebuild from canonical rows, without trusting or importing the exported
        // file. No timestamp or nonce is added to manufacture a new content hash.
        let mut tx = db::writer::begin_repository_transaction(
            pool,
            "executor.generate_declared_run_state_output",
        )
        .await?;
        artifact_contracts::rebuild_run_state_projection_tx(&mut tx, run.id).await?;
        tx.commit().await?;
        let row = artifact_contracts::find_run_state_projection(pool, run.id)
            .await?
            .context("run_state projection missing after rebuild")?;
        let exported_path = row.exported_run_state_path.as_deref().map(|path| {
            let path = Path::new(path);
            if path.is_absolute() {
                path.to_path_buf()
            } else {
                Path::new(&run.workspace_root).join(path)
            }
        });
        anyhow::ensure!(
            row.run_id == run.id
                && exported_path.as_deref() == Some(Path::new(&spec.target_path))
                && row.run_state_json["run_id"].as_str() == Some(run.id.to_string().as_str())
                && row.run_state_json["schema_version"] == "run-state-projection.v1"
                && row.run_state_json["active_index_owner"] == "sqlite",
            "run_state projection identity differs from the current run"
        );
        let bytes = serde_json::to_vec_pretty(&row.run_state_json)?;
        anyhow::ensure!(
            bytes.len() as u64 <= spec.max_bytes,
            "run_state projection exceeds output limit"
        );
        // Repair a missing or agent-modified export using the existing protected
        // output writer; acceptance below uses these DB bytes, not a reread.
        write_discovered_output(
            &spec.target_path,
            &bytes,
            Some(&trusted_output_root_for_run(run)),
        )?;
        Ok(bytes)
    }
    .await;
    Some(GeneratedRunStateOutput {
        target_path: spec.target_path.clone(),
        bytes,
    })
}

const CONTROL_PLANE_RUN_STATE_UNAVAILABLE: &str = "control_plane_run_state_unavailable";

pub(crate) fn is_control_plane_run_state_failure(facts: &AgentExecutionRuntimeFacts) -> bool {
    facts.failure_kind == Some(AgentFailureKind::Unknown)
        && facts.operator_action_hint == Some(OperatorActionHint::InspectLogs)
        && facts.supervision_classification.as_deref() == Some(CONTROL_PLANE_RUN_STATE_UNAVAILABLE)
}

fn sha256_digest(bytes: &[u8]) -> String {
    format!("sha256:{:x}", Sha256::digest(bytes))
}

fn sha256_hex_digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

#[allow(clippy::too_many_arguments)]
fn p086_canonical_request_fingerprint(
    agent_execution_id: &str,
    run_id: &str,
    stage_execution_id: &str,
    caller_principal_id: &str,
    mode: &str,
    trigger_kind: &str,
    idempotency_scope: &str,
    idempotency_key: &str,
    lead_decision_artifact_id: Option<&str>,
    lead_decision_artifact_sha256: Option<&str>,
    continuation_instruction_sha256: Option<&str>,
    request_context: Option<&serde_json::Value>,
) -> String {
    let mut map: BTreeMap<&str, serde_json::Value> = BTreeMap::new();
    map.insert("command", serde_json::json!("agents.continue_work"));
    map.insert("agent_execution_id", serde_json::json!(agent_execution_id));
    map.insert("run_id", serde_json::json!(run_id));
    map.insert("stage_execution_id", serde_json::json!(stage_execution_id));
    map.insert(
        "caller_principal_id",
        serde_json::json!(caller_principal_id),
    );
    map.insert("mode", serde_json::json!(mode));
    map.insert("trigger_kind", serde_json::json!(trigger_kind));
    map.insert("idempotency_scope", serde_json::json!(idempotency_scope));
    map.insert("idempotency_key", serde_json::json!(idempotency_key));
    if let Some(value) = lead_decision_artifact_id {
        map.insert("lead_decision_artifact_id", serde_json::json!(value));
    }
    if let Some(value) = lead_decision_artifact_sha256 {
        map.insert("lead_decision_artifact_sha256", serde_json::json!(value));
    }
    if let Some(value) = continuation_instruction_sha256 {
        map.insert("continuation_instruction_sha256", serde_json::json!(value));
    }
    if let Some(value) = request_context {
        map.insert("request_context", value.clone());
    }
    let canonical_json = serde_json::to_string(&map)
        .expect("BTreeMap<&str, Value> always serializes")
        .replace("\r\n", "\n");
    sha256_hex_digest(canonical_json.as_bytes())
}

fn degraded_policy_allows_valid_failed_outputs(
    policy: &workflow::plan::DegradedOutputPolicy,
    validation: &TaskValidationSummary,
    failure_kind: &str,
) -> bool {
    if policy.mode != "allow_valid_contract_outputs" {
        return false;
    }
    if policy.max_settlement != "valid_outputs_from_failed_execution" {
        return false;
    }
    if !policy.failure_kinds.is_empty()
        && !policy
            .failure_kinds
            .iter()
            .any(|allowed| allowed == failure_kind)
    {
        return false;
    }
    if validation.failure_class.is_some() || validation.output_results.is_empty() {
        return false;
    }
    validation.output_results.iter().all(|result| {
        result.status == domain::validation::ValidationStatus::Passed
            && result.contract_id.as_ref().is_some_and(|contract_id| {
                policy
                    .contracts
                    .iter()
                    .any(|allowed| allowed == contract_id)
            })
    })
}

async fn input_manifest_for_continuation(
    pool: &SqlitePool,
    run_id: RunId,
    stage_execution_id: &str,
    agent_execution_id: &str,
) -> Result<Option<acp::input_context::InputManifest>> {
    let payloads: Vec<String> = sqlx::query_scalar(
        "SELECT payload_json FROM work_items
         WHERE kind = 'invoke_agent' AND run_id = ?1
           AND json_extract(payload_json, '$.stage_execution_id') = ?2
           AND json_extract(payload_json, '$.p058_claimed.agent_execution_id') = ?3
         LIMIT 2",
    )
    .bind(run_id.to_string())
    .bind(stage_execution_id)
    .bind(agent_execution_id)
    .fetch_all(pool)
    .await
    .context("input_context_continuation_source_unavailable")?;
    let [payload_json] = payloads.as_slice() else {
        anyhow::bail!("input_context_continuation_source_missing_or_ambiguous");
    };
    let payload: serde_json::Value =
        serde_json::from_str(payload_json).context("input_context_continuation_source_invalid")?;
    let prompt = payload
        .get("prompt")
        .and_then(serde_json::Value::as_str)
        .context("input_context_continuation_source_prompt_missing")?;
    acp::input_context::manifest_from_prompt(prompt)
        .map_err(|_| anyhow::anyhow!("input_context_continuation_manifest_invalid"))
}

fn runtime_facts_for_headless_preparation_error(
    agent_exec_id: domain::ids::AgentExecutionId,
    error: &Error,
    project_selector: Option<&str>,
    now: chrono::DateTime<chrono::Utc>,
) -> AgentExecutionRuntimeFacts {
    let mut facts = AgentExecutionRuntimeFacts::defaults_for(agent_exec_id, now);
    let trust = error.downcast_ref::<acp::xcode_headless_runtime::ProjectTrustAdmissionFailure>();
    let preparation = error.downcast_ref::<acp::xcode_headless::HeadlessPreparationFailure>();
    let held = matches!(
        error.downcast_ref::<acp::xcode_coordinator::CoordinatorError>(),
        Some(acp::xcode_coordinator::CoordinatorError::ProjectHeld)
    ) || matches!(
        error.downcast_ref::<acp::XcodeJournalError>(),
        Some(acp::XcodeJournalError::ProjectHeld)
    ) || matches!(
        error.downcast_ref::<acp::xcode_headless_runtime::HeadlessRuntimeError>(),
        Some(acp::xcode_headless_runtime::HeadlessRuntimeError::ProjectHeld)
    );
    // boundary-no-op: extends existing operator-only preflight evidence; no API capability or caller authorization changes.
    let message = error.to_string();
    let code = trust
        .map(|failure| failure.reason_code.as_str())
        .or_else(|| preparation.map(|failure| failure.code()))
        .or_else(|| held.then_some("headless_project_held"))
        .unwrap_or_else(|| {
            if !message.is_empty()
                && message.len() <= 80
                && message
                    .bytes()
                    .all(|byte| byte.is_ascii_lowercase() || byte == b'_')
            {
                &message
            } else {
                "headless_preparation_failed"
            }
        });
    let review_trust = trust.is_some_and(|failure| {
        matches!(
            failure.reason_code.as_str(),
            "project_trust_required" | "project_trust_revoked" | "project_trust_ambiguous"
        )
    });
    let reconcile_effect = preparation.is_some_and(|failure| failure.effect_attempt_id.is_some())
        || matches!(
            code,
            "headless_open_outcome_unknown"
                | "headless_outcome_unknown"
                | "headless_project_held"
                | "project_held"
                | "xcode_effect_project_held"
        );
    let (disposition, recovery, operator_message) = if reconcile_effect {
        (
            "reconcile_headless_effect",
            "evidence_backed_effect_reconciliation_then_stage_retry",
            "Inspect the exact headless Xcode effect and its project hold in operator diagnostics. Reconcile the outcome using evidence accepted by the effect contract before explicitly retrying the failed stage. Preserve the hold and do not replay an unknown operation. The provider was not launched.",
        )
    } else if review_trust {
        (
            "review_exact_project_trust",
            "explicit_trust_decision_then_stage_retry",
            "Review project trust and any conflicting grants for this run's exact execution root and Xcode project in the operator diagnostics. Use the authenticated xcode-admin trust-grant procedure only after an explicit operator decision and a valid trust store; then explicitly retry the failed stage. Provider permissions do not grant project trust.",
        )
    } else {
        (
            "inspect_headless_runtime",
            "resolve_headless_prerequisite_then_stage_retry",
            "Inspect the headless Xcode preparation failure in the operator diagnostics, resolve the reported prerequisite, then explicitly retry the failed stage. The provider was not launched.",
        )
    };
    facts.failure_kind = Some(AgentFailureKind::XcodeHostEnvironmentError);
    facts.failure_kind_raw_debug = Some(redact_runtime_message(&format!("{error:#}")));
    facts.failure_message_redacted = Some(format!("{code}: {operator_message}"));
    facts.operator_action_hint = Some(OperatorActionHint::InspectLogs);
    facts.supervision_classification = Some("xcode_headless_prelaunch_failed".into());
    facts.runtime_preflight_phase = Some("failed_no_launch".into());
    facts.runtime_preflight_attempt_count = Some(1);
    facts.runtime_preflight_provider_launched = Some(false);
    facts.runtime_preflight_remediation = Some(disposition.into());
    facts.runtime_preflight_json = Some(serde_json::json!({
        "schema_version": 1,
        "boundary": if trust.is_some() { "xcode_project_trust" } else { "xcode_headless_preparation" },
        "error_code": code,
        "headless_preparation_failure": preparation,
        "root": trust.map(|failure| &failure.root),
        "project_key": trust.map(|failure| &failure.project_key),
        "project_selector": project_selector,
        "provider_launched": false,
        "automatic_retry_allowed": false,
        "operator_disposition": disposition,
        "recovery": recovery,
        "operator_message": operator_message,
    }).to_string());
    facts
}

fn runtime_facts_for_acp_error(
    agent_exec_id: domain::ids::AgentExecutionId,
    error: &Error,
    now: chrono::DateTime<chrono::Utc>,
) -> AgentExecutionRuntimeFacts {
    let mut facts = AgentExecutionRuntimeFacts::defaults_for(agent_exec_id, now);
    let message = error.to_string();
    facts.failure_kind_raw_debug = Some(redact_runtime_message(&format!("{error:#}")));
    facts.failure_message_redacted = Some(redact_runtime_message(&message));
    if acp::input_context::is_input_context_error(error) {
        facts.failure_kind = Some(AgentFailureKind::Unknown);
        facts.operator_action_hint = Some(OperatorActionHint::InspectLogs);
        facts.output_settlement = AgentOutputSettlement::None;
        facts.retry_after = None;
        facts.transport_error_code = None;
        facts.supervision_classification = Some("input_context_preflight_failed".into());
        facts.runtime_preflight_phase = Some("failed_no_launch".into());
        facts.runtime_preflight_provider_launched = Some(false);
        return facts;
    }
    let classification = classify_observation(observation_from_acp_error_message(&message));
    let provider_startup_failure = classification_skips_output_contract_repair(&classification);
    facts.retry_after = retry_after_or_default_for_provider_quota(&classification, now);
    facts.failure_kind = Some(classification.failure_kind);
    facts.operator_action_hint = Some(classification.operator_action_hint);
    facts.output_settlement = if provider_startup_failure {
        AgentOutputSettlement::None
    } else {
        AgentOutputSettlement::MissingRequiredOutputs
    };
    facts.transport_error_code = classification.transport_error_code;
    facts.supervision_classification = classification.supervision_classification;
    if let Some(receipt) = acp::runtime_receipt_from_error(error) {
        enrich_runtime_facts_with_receipt(&mut facts, receipt);
    }
    facts
}

fn classification_skips_output_contract_repair(
    classification: &RuntimeFailureClassification,
) -> bool {
    matches!(
        classification.transport_error_code.as_deref(),
        Some("ACP_INITIALIZE_HANDSHAKE_FAILED" | "ACP_SESSION_IDENTITY_CONFLICT")
    ) || matches!(
        classification.supervision_classification.as_deref(),
        Some("acp_initialize_handshake_failed" | "session_identity_conflict")
    )
}

fn runtime_receipt_record_from_receipt(
    agent_exec_id: domain::ids::AgentExecutionId,
    receipt: &acp::AcpRuntimeReceipt,
    now: chrono::DateTime<chrono::Utc>,
) -> Result<AgentExecutionRuntimeReceiptRecord> {
    let event_count = receipt.counters.total_messages
        + receipt.counters.permission_request_count
        + receipt.counters.permission_grant_sent_count
        + receipt.counters.permission_grant_failed_count;
    Ok(AgentExecutionRuntimeReceiptRecord {
        agent_execution_id: agent_exec_id,
        provider: receipt.provider.clone(),
        transport_family: receipt.transport_family.clone(),
        status: receipt.status.clone(),
        failure_phase: receipt.failure_phase.clone(),
        event_count,
        last_event_kind: receipt.last_events.last().map(|event| event.kind.clone()),
        last_event_at_ms: receipt.last_events.last().map(|event| event.at_ms as i64),
        receipt_json: serde_json::to_string(receipt)?,
        created_at: now,
        updated_at: now,
    })
}

fn retry_after_or_default_for_provider_quota(
    classification: &RuntimeFailureClassification,
    now: chrono::DateTime<chrono::Utc>,
) -> Option<chrono::DateTime<chrono::Utc>> {
    if classification.failure_kind == AgentFailureKind::ProviderQuota {
        Some(
            classification.retry_after.unwrap_or(
                now + chrono::Duration::seconds(DEFAULT_PROVIDER_QUOTA_RETRY_DELAY_SECONDS),
            ),
        )
    } else {
        classification.retry_after
    }
}

fn provider_quota_retry_after_from_runtime_receipt(
    runtime_receipt: &acp::AcpRuntimeReceipt,
    observed_at: chrono::DateTime<chrono::Utc>,
) -> Option<chrono::DateTime<chrono::Utc>> {
    runtime_receipt
        .provider_error_message_redacted
        .as_deref()
        .map(|message| {
            crate::failure_classifier::observation_from_acp_error_message_at(message, observed_at)
        })
        .and_then(|observation| match observation {
            crate::failure_classifier::RuntimeFailureObservation::ProviderQuota { retry_after } => {
                retry_after
            }
            _ => None,
        })
}

fn runtime_prompt_receipt_record_from_receipt(
    agent_exec_id: domain::ids::AgentExecutionId,
    receipt: &acp::AcpRuntimeReceipt,
    now: chrono::DateTime<chrono::Utc>,
    prompt_kind: &str,
    turn_index: i64,
    prompt_template_id: &str,
    prompt_template_version: &str,
    prompt_text: &str,
    repair_or_settlement_reason: &str,
    redacted_prompt_artifact_path: Option<&str>,
    expected_output_contract_snapshot_sha256: Option<&str>,
    expected_output_contract_snapshot_path: Option<&str>,
) -> Result<AgentExecutionRuntimePromptReceiptRecord> {
    let runtime_receipt = runtime_receipt_record_from_receipt(agent_exec_id, receipt, now)?;
    Ok(AgentExecutionRuntimePromptReceiptRecord {
        runtime_receipt_id: format!("{agent_exec_id}:{prompt_kind}:{turn_index}"),
        agent_execution_id: agent_exec_id,
        prompt_kind: prompt_kind.to_string(),
        turn_index,
        prompt_template_id: Some(prompt_template_id.to_string()),
        prompt_template_version: Some(prompt_template_version.parse().unwrap_or(1)),
        prompt_sha256: Some(sha256_hex(prompt_text.as_bytes())),
        redacted_prompt_artifact_path: redacted_prompt_artifact_path.map(str::to_string),
        expected_output_contract_snapshot_sha256: expected_output_contract_snapshot_sha256
            .map(str::to_string),
        expected_output_contract_snapshot_path: expected_output_contract_snapshot_path
            .map(str::to_string),
        repair_or_settlement_reason: Some(repair_or_settlement_reason.to_string()),
        runtime_receipt,
    })
}

fn sha256_hex(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn enrich_runtime_facts_with_receipt(
    facts: &mut AgentExecutionRuntimeFacts,
    receipt: &acp::AcpRuntimeReceipt,
) {
    let counters = &receipt.counters;
    let has_provider_activity = counters.permission_request_count > 0
        || counters.permission_grant_sent_count > 0
        || counters.session_update_count > 0
        || counters.tool_call_count > 0
        || counters.tool_call_update_count > 0
        || counters.agent_message_chunk_count > 0
        || counters.agent_thought_chunk_count > 0
        || counters.plan_update_count > 0
        || counters.meaningful_progress_count > 0;
    let waiting_on_permission_roundtrip =
        counters.permission_request_count > counters.permission_grant_sent_count;

    facts.supervision_classification = if waiting_on_permission_roundtrip {
        Some("waiting_on_permission_roundtrip".to_string())
    } else if facts.output_settlement == AgentOutputSettlement::MissingRequiredOutputs
        && receipt_indicates_recoverable_handoff_gap(receipt)
    {
        facts.failure_kind = Some(AgentFailureKind::MissingRequiredOutputs);
        facts.operator_action_hint = Some(OperatorActionHint::Retry);
        facts.transport_error_code = Some("ACP_HANDOFF_IDLE_AFTER_DIFF".to_string());
        Some("recoverable_handoff_gap_after_provider_progress".to_string())
    } else if has_provider_activity {
        Some("provider_active_without_terminal_response".to_string())
    } else {
        facts.supervision_classification.clone()
    };
}

fn receipt_indicates_recoverable_handoff_gap(receipt: &acp::AcpRuntimeReceipt) -> bool {
    if receipt.status != "failed" {
        return false;
    }
    if !matches!(
        receipt.failure_phase.as_deref(),
        Some("read_poll_elapsed_without_message" | "idle_timeout" | "progress_timeout")
    ) {
        return false;
    }
    let counters = &receipt.counters;
    if counters.permission_request_count > counters.permission_grant_sent_count {
        return false;
    }
    if counters.meaningful_progress_count == 0 || counters.session_update_count == 0 {
        return false;
    }
    receipt.last_events.iter().any(|event| {
        event.kind == "session_update:text_chunk"
            || event
                .detail
                .as_deref()
                .is_some_and(|detail| detail.contains("diff"))
    })
}

fn suppress_interactive_review_xcode_mcp_for_invocation(
    agent_id: &str,
    backend_profile_id: Option<&str>,
    permission_profile: Option<&str>,
) -> bool {
    let readonly_review_permission = matches!(
        permission_profile,
        Some("RO_REVIEW" | "RO_VERIFY" | "RO_PREPUSH_VERIFY")
    );
    let proposal_authoring = matches!(agent_id, "proposal_writer")
        || matches!(permission_profile, Some("PROPOSAL_WRITE"));
    proposal_authoring
        || (readonly_review_permission
            && (agent_id.starts_with("proposal_reviewer_")
                || matches!(
                    agent_id,
                    "proposal_implementation_auditor" | "prepush_code_reviewer"
                )
                || matches!(
                    backend_profile_id,
                    Some("codex_audit_high" | "claude_prepush_medium")
                )))
}

fn ensure_xcode_mcp_requested_for_host_execution(
    requested_mcp_server_ids: &mut Vec<String>,
    requires_xcode_runtime: bool,
    suppress_interactive_xcode_mcp: bool,
) -> bool {
    if !requires_xcode_runtime || suppress_interactive_xcode_mcp {
        return false;
    }
    if requested_mcp_server_ids.iter().any(|id| id == "xcode") {
        return false;
    }
    requested_mcp_server_ids.push("xcode".to_string());
    true
}

fn xcode_broker_required_for_invocation(
    requested_mcp_server_ids: &[String],
    explicit_xcode_broker_required: bool,
    requires_xcode_runtime: bool,
    suppress_interactive_xcode_mcp: bool,
) -> bool {
    !suppress_interactive_xcode_mcp
        && (explicit_xcode_broker_required
            || requires_xcode_runtime
            || requested_mcp_server_ids.iter().any(|id| id == "xcode"))
}

fn session_scope_can_remain_live_after_settlement(scope: &str) -> bool {
    scope != "none"
}

fn should_keep_invocation_session_alive(
    policy_decision: Option<&SessionPolicyDecision>,
    declared_outputs_present: bool,
) -> bool {
    let Some(decision) = policy_decision else {
        return false;
    };
    declared_outputs_present
        || session_scope_can_remain_live_after_settlement(&decision.lineage.session_reuse_scope)
}

fn should_close_transient_invocation_session_after_settlement(
    policy_decision: Option<&SessionPolicyDecision>,
) -> bool {
    policy_decision.is_some_and(|decision| {
        !session_scope_can_remain_live_after_settlement(&decision.lineage.session_reuse_scope)
    })
}

fn transient_invocation_session_close_timeout() -> Duration {
    Duration::from_secs(2)
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum TransientInvocationCloseOutcome {
    Closed,
    TimedOut,
    Failed(String),
}

async fn await_transient_invocation_close_with_timeout<F>(
    close: F,
    timeout: Duration,
) -> TransientInvocationCloseOutcome
where
    F: std::future::Future<Output = Result<()>>,
{
    match tokio::time::timeout(timeout, close).await {
        Ok(Ok(())) => TransientInvocationCloseOutcome::Closed,
        Ok(Err(error)) => TransientInvocationCloseOutcome::Failed(error.to_string()),
        Err(_) => TransientInvocationCloseOutcome::TimedOut,
    }
}

fn should_reuse_existing_invocation_session(
    policy_should_reuse_live_session: bool,
    xcode_shim_required: bool,
) -> bool {
    policy_should_reuse_live_session && !xcode_shim_required
}

fn should_force_fresh_generation_for_xcode_shim(
    policy_decision: Option<&SessionPolicyDecision>,
    xcode_shim_required: bool,
) -> bool {
    xcode_shim_required
        && policy_decision
            .map(|decision| decision.should_reuse_live_session)
            .unwrap_or(false)
}

fn provider_session_id_for_invocation_request(
    policy_decision: Option<&SessionPolicyDecision>,
    reuse_existing_session: bool,
) -> Option<String> {
    reuse_existing_session
        .then(|| {
            policy_decision.and_then(|decision| decision.generation.provider_session_id.clone())
        })
        .flatten()
}

fn is_active_prompt_closed_transport_error(message: &str) -> bool {
    message
        .to_ascii_lowercase()
        .contains("session closed during active prompt")
}

fn is_session_identity_conflict_error_message(message: &str) -> bool {
    let classification = classify_observation(observation_from_acp_error_message(message));
    classification.transport_error_code.as_deref() == Some("ACP_SESSION_IDENTITY_CONFLICT")
}

fn is_work_item_requeued(error: &Error) -> bool {
    error.downcast_ref::<WorkItemRequeued>().is_some()
}

fn is_transient_persistence_contention_error(error: &Error) -> bool {
    if acp::input_context::is_input_context_error(error) {
        return false;
    }
    let message = format!("{error:#}").to_ascii_lowercase();
    message.contains("error returned from database: (code: 5)")
        || message.contains("error returned from database: (code: 6)")
        || message.contains("sqlite_busy")
        || message.contains("sqlite_locked")
        || message.contains("database is locked")
        || message.contains("database is busy")
        || (message.contains("dbwriter")
            && message.contains("did not commit")
            && message.contains("write_timeout"))
}

fn runtime_facts_for_execution_result(
    agent_exec_id: domain::ids::AgentExecutionId,
    result_status: AgentStatus,
    validation_summary: Option<&TaskValidationSummary>,
    observed_failure_classification: Option<RuntimeFailureClassification>,
    now: chrono::DateTime<chrono::Utc>,
    close_diagnostic: Option<&acp::AcpCloseDiagnostic>,
    runtime_receipt: Option<&acp::AcpRuntimeReceipt>,
    runtime_tool_path_preflight_json: Option<&str>,
) -> AgentExecutionRuntimeFacts {
    let mut facts = AgentExecutionRuntimeFacts::defaults_for(agent_exec_id, now);
    facts.valid_required_outputs = validation_summary.is_some_and(|summary| {
        summary.failure_class.is_none()
            && !summary.output_results.is_empty()
            && summary
                .output_results
                .iter()
                .all(|result| result.status == domain::validation::ValidationStatus::Passed)
    });
    let provider_quota_classification = observed_failure_classification
        .as_ref()
        .filter(|classification| classification.failure_kind == AgentFailureKind::ProviderQuota)
        .cloned()
        .or_else(|| {
            runtime_receipt.and_then(|receipt| {
                (receipt.failure_phase.as_deref() == Some("provider_quota")).then(|| {
                    classify_observation(
                        crate::failure_classifier::RuntimeFailureObservation::ProviderQuota {
                            retry_after: provider_quota_retry_after_from_runtime_receipt(
                                receipt, now,
                            ),
                        },
                    )
                })
            })
        });
    match validation_summary.and_then(|summary| summary.failure_class.as_ref()) {
        Some(domain::validation::ValidationFailureClass::NoOutputProduced)
            if provider_quota_classification.is_some() =>
        {
            let classification = provider_quota_classification
                .as_ref()
                .expect("checked above");
            facts.failure_kind = Some(classification.failure_kind.clone());
            facts.operator_action_hint = Some(classification.operator_action_hint.clone());
            facts.retry_after = retry_after_or_default_for_provider_quota(classification, now);
            facts.transport_error_code = classification.transport_error_code.clone();
            facts.supervision_classification = classification.supervision_classification.clone();
            facts.output_settlement = AgentOutputSettlement::MissingRequiredOutputs;
        }
        Some(domain::validation::ValidationFailureClass::NoOutputProduced)
            if observed_failure_classification
                .as_ref()
                .is_some_and(classification_skips_output_contract_repair) =>
        {
            let classification = observed_failure_classification
                .as_ref()
                .expect("checked above");
            facts.failure_kind = Some(classification.failure_kind.clone());
            facts.operator_action_hint = Some(classification.operator_action_hint.clone());
            facts.retry_after = retry_after_or_default_for_provider_quota(classification, now);
            facts.transport_error_code = classification.transport_error_code.clone();
            facts.supervision_classification = classification.supervision_classification.clone();
            facts.output_settlement = AgentOutputSettlement::None;
        }
        Some(domain::validation::ValidationFailureClass::NoOutputProduced)
        | Some(domain::validation::ValidationFailureClass::MissingRequiredOutputs) => {
            facts.failure_kind = Some(AgentFailureKind::MissingRequiredOutputs);
            facts.operator_action_hint = Some(OperatorActionHint::Retry);
            facts.output_settlement = AgentOutputSettlement::MissingRequiredOutputs;
        }
        Some(domain::validation::ValidationFailureClass::OutputContractMismatch)
        | Some(domain::validation::ValidationFailureClass::EmptyOutput)
        | Some(domain::validation::ValidationFailureClass::PersistenceFailure)
        | Some(domain::validation::ValidationFailureClass::InvalidRequiredOutputs)
        | Some(domain::validation::ValidationFailureClass::ProviderModeMismatch) => {
            facts.failure_kind = Some(AgentFailureKind::InvalidOutputContract);
            facts.operator_action_hint = Some(OperatorActionHint::Retry);
            facts.output_settlement = AgentOutputSettlement::InvalidRequiredOutputs;
        }
        None if result_status == AgentStatus::Failed && facts.valid_required_outputs => {
            if let Some(classification) = observed_failure_classification.as_ref() {
                facts.failure_kind = Some(classification.failure_kind.clone());
                facts.operator_action_hint = Some(classification.operator_action_hint.clone());
                facts.retry_after = retry_after_or_default_for_provider_quota(classification, now);
                facts.transport_error_code = classification.transport_error_code.clone();
                facts.supervision_classification =
                    classification.supervision_classification.clone();
            } else {
                facts.failure_kind = Some(AgentFailureKind::ProviderInternalError);
                facts.operator_action_hint = Some(OperatorActionHint::Retry);
            }
            facts.output_settlement = AgentOutputSettlement::ValidOutputsFromFailedExecution;
        }
        None if result_status == AgentStatus::Failed => {
            if let Some(classification) = observed_failure_classification.as_ref() {
                facts.failure_kind = Some(classification.failure_kind.clone());
                facts.operator_action_hint = Some(classification.operator_action_hint.clone());
                facts.retry_after = retry_after_or_default_for_provider_quota(classification, now);
                facts.transport_error_code = classification.transport_error_code.clone();
                facts.supervision_classification =
                    classification.supervision_classification.clone();
            } else {
                facts.failure_kind = Some(AgentFailureKind::ProviderInternalError);
                facts.operator_action_hint = Some(OperatorActionHint::Retry);
            }
            facts.output_settlement = AgentOutputSettlement::MissingRequiredOutputs;
        }
        None => {
            facts.output_settlement = AgentOutputSettlement::ValidOutputsFromCompletedExecution;
        }
    }
    if let Some(close_diagnostic) = close_diagnostic {
        facts.transport_error_code = close_diagnostic
            .transport_error_code
            .clone()
            .or(facts.transport_error_code);
        facts.provider_exit_status = close_diagnostic
            .provider_exit_status
            .or(facts.provider_exit_status);
        facts.failure_message_redacted = Some(redact_runtime_message(&close_diagnostic.message));
        facts.supervision_classification = Some(
            if facts.valid_required_outputs {
                "nonblocking_close_after_valid_output"
            } else {
                "acp_close_diagnostic"
            }
            .to_string(),
        );
    }
    if let Some(receipt) = runtime_receipt {
        enrich_runtime_facts_with_receipt(&mut facts, receipt);
    }
    p090_enrich_runtime_facts_with_preflight_json(&mut facts, runtime_tool_path_preflight_json);
    if let Some(summary) = validation_summary.filter(|summary| {
        summary.failure_class
            == Some(domain::validation::ValidationFailureClass::PersistenceFailure)
            && summary.failure_summary.as_deref().is_some_and(|message| {
                message
                    .strip_prefix(CONTROL_PLANE_RUN_STATE_UNAVAILABLE)
                    .is_some_and(|detail| detail.starts_with(':'))
            })
            && summary.output_results.iter().any(|result| {
                result.output_name == "run_state"
                    && result.status == domain::validation::ValidationStatus::Failed
            })
    }) {
        // The projection failed after provider execution. Preserve receipt/exit
        // evidence, but do not let a close diagnostic reclassify this engine-owned
        // failure as a reason to launch another provider.
        facts.failure_kind = Some(AgentFailureKind::Unknown);
        facts.operator_action_hint = Some(OperatorActionHint::InspectLogs);
        facts.supervision_classification = Some(CONTROL_PLANE_RUN_STATE_UNAVAILABLE.into());
        facts.failure_message_redacted = summary
            .failure_summary
            .as_deref()
            .map(redact_runtime_message);
        facts.retry_after = None;
        facts.transport_error_code = None;
        facts.valid_required_outputs = false;
        facts.output_settlement = AgentOutputSettlement::InvalidRequiredOutputs;
    }
    facts
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct RequiredWorkflowConflictResolution {
    conflict_id: String,
    candidate_transition_hash: String,
    selected_transition_id: Option<String>,
    selected_next_state_id: Option<String>,
    resolution_reason: String,
}

fn workflow_conflict_resolution_validation_message(
    required: &RequiredWorkflowConflictResolution,
) -> String {
    format!(
        "proposal_revision_summary.workflow_conflict_resolution must include conflict_id={}, \
         candidate_transition_hash={}, resolution_reason, applied=true, and non-empty applied_changes",
        required.conflict_id, required.candidate_transition_hash
    )
}

fn proposal_writer_conflict_resolution_is_acknowledged(
    captured_outputs: &[CapturedOutput],
    required: &RequiredWorkflowConflictResolution,
) -> bool {
    let Some(bytes) = captured_outputs
        .iter()
        .find(|output| output.declared.output_name == "proposal_revision_summary")
        .and_then(|output| output.machine_bytes.as_deref())
    else {
        return false;
    };
    let Ok(value) = serde_json::from_slice::<serde_json::Value>(bytes) else {
        return false;
    };
    let Some(resolution) = value
        .get("workflow_conflict_resolution")
        .and_then(serde_json::Value::as_object)
    else {
        return false;
    };

    let matches_identity = resolution
        .get("conflict_id")
        .and_then(serde_json::Value::as_str)
        == Some(required.conflict_id.as_str())
        && resolution
            .get("candidate_transition_hash")
            .and_then(serde_json::Value::as_str)
            == Some(required.candidate_transition_hash.as_str())
        && resolution
            .get("resolution_reason")
            .and_then(serde_json::Value::as_str)
            == Some(required.resolution_reason.as_str());
    if !matches_identity {
        return false;
    }

    if let Some(expected) = required.selected_transition_id.as_deref() {
        if resolution
            .get("selected_transition_id")
            .and_then(serde_json::Value::as_str)
            != Some(expected)
        {
            return false;
        }
    }
    if let Some(expected) = required.selected_next_state_id.as_deref() {
        if resolution
            .get("selected_next_state_id")
            .and_then(serde_json::Value::as_str)
            != Some(expected)
        {
            return false;
        }
    }

    resolution
        .get("applied")
        .and_then(serde_json::Value::as_bool)
        == Some(true)
        && resolution
            .get("applied_changes")
            .and_then(serde_json::Value::as_array)
            .is_some_and(|changes| !changes.is_empty())
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ProposalWriterBacklogContext {
    review_pass_id: String,
    item_ids: HashSet<String>,
    item_families: HashSet<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ProposalWriterBacklogValidationIssue {
    output_name: String,
    validation_error: String,
}

fn parse_proposal_writer_backlog_context(bytes: &[u8]) -> Option<ProposalWriterBacklogContext> {
    let value = serde_json::from_slice::<serde_json::Value>(bytes).ok()?;
    let review_pass_id = value
        .get("review_pass_id")
        .and_then(serde_json::Value::as_str)?
        .trim()
        .to_string();
    if review_pass_id.is_empty() {
        return None;
    }

    let item_ids: HashSet<String> = value
        .get("items")
        .and_then(serde_json::Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|item| item.get("id").and_then(serde_json::Value::as_str))
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .map(ToOwned::to_owned)
        .collect();
    if item_ids.is_empty() {
        return None;
    }

    let item_families = item_ids
        .iter()
        .filter_map(|id| backlog_id_family(id))
        .collect();

    Some(ProposalWriterBacklogContext {
        review_pass_id,
        item_ids,
        item_families,
    })
}

fn backlog_id_family(id: &str) -> Option<String> {
    let trimmed = id.trim();
    if trimmed.is_empty() {
        return None;
    }
    let family = trimmed.trim_end_matches(|ch: char| ch.is_ascii_digit());
    (family != trimmed).then(|| family.to_string())
}

fn captured_output_json<'a>(
    captured_outputs: &'a [CapturedOutput],
    output_name: &str,
) -> Option<serde_json::Value> {
    let bytes = captured_outputs
        .iter()
        .find(|output| output.declared.output_name == output_name)
        .and_then(|output| output.machine_bytes.as_deref())?;
    serde_json::from_slice::<serde_json::Value>(bytes).ok()
}

fn captured_output<'a>(
    captured_outputs: &'a [CapturedOutput],
    output_name: &str,
) -> Option<&'a CapturedOutput> {
    captured_outputs
        .iter()
        .find(|output| output.declared.output_name == output_name)
}

fn collect_backlog_item_ids(value: Option<&serde_json::Value>) -> Vec<String> {
    let Some(serde_json::Value::Array(items)) = value else {
        return Vec::new();
    };
    items
        .iter()
        .filter_map(|item| match item {
            serde_json::Value::String(id) => Some(id.trim().to_string()),
            serde_json::Value::Object(map) => map
                .get("id")
                .and_then(serde_json::Value::as_str)
                .map(str::trim)
                .map(ToOwned::to_owned),
            _ => None,
        })
        .filter(|id| !id.is_empty())
        .collect()
}

fn candidate_blocker_ids_from_text(text: &str) -> Vec<String> {
    let mut ids = Vec::new();
    let mut current = String::new();
    for ch in text.chars() {
        if ch.is_ascii_uppercase() || ch.is_ascii_digit() || ch == '-' {
            current.push(ch);
            continue;
        }
        if current.contains('-') && current.chars().any(|c| c.is_ascii_digit()) {
            ids.push(std::mem::take(&mut current));
        } else {
            current.clear();
        }
    }
    if current.contains('-') && current.chars().any(|c| c.is_ascii_digit()) {
        ids.push(current);
    }
    ids
}

fn stale_backlog_ids_in_strings<'a>(
    lines: impl IntoIterator<Item = &'a str>,
    context: &ProposalWriterBacklogContext,
) -> Vec<String> {
    let mut stale = HashSet::new();
    for line in lines {
        for candidate in candidate_blocker_ids_from_text(line) {
            let Some(family) = backlog_id_family(&candidate) else {
                continue;
            };
            if context.item_families.contains(&family) && !context.item_ids.contains(&candidate) {
                stale.insert(candidate);
            }
        }
    }
    let mut ids: Vec<String> = stale.into_iter().collect();
    ids.sort();
    ids
}

fn proposal_writer_backlog_alignment_issues_from_outputs(
    captured_outputs: &[CapturedOutput],
    backlog: &ProposalWriterBacklogContext,
) -> Vec<ProposalWriterBacklogValidationIssue> {
    let mut issues = Vec::new();

    if let Some(coverage) = captured_output_json(captured_outputs, "proposal_feedback_coverage") {
        let source_review_pass_id = coverage
            .get("source_review_pass_id")
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .unwrap_or_default();
        if !source_review_pass_id.is_empty() && source_review_pass_id != backlog.review_pass_id {
            issues.push(ProposalWriterBacklogValidationIssue {
                output_name: "proposal_feedback_coverage".to_string(),
                validation_error: format!(
                    "proposal_feedback_coverage.source_review_pass_id={} must match current score_lift_backlog.review_pass_id={}",
                    source_review_pass_id, backlog.review_pass_id
                ),
            });
        }

        for field in [
            "backlog_items_addressed",
            "backlog_items_unresolved",
            "backlog_items_deferred",
            "backlog_items_disputed",
        ] {
            let mut unknown: Vec<String> = collect_backlog_item_ids(coverage.get(field))
                .into_iter()
                .filter(|id| !backlog.item_ids.contains(id))
                .collect();
            if unknown.is_empty() {
                continue;
            }
            unknown.sort();
            unknown.dedup();
            issues.push(ProposalWriterBacklogValidationIssue {
                output_name: "proposal_feedback_coverage".to_string(),
                validation_error: format!(
                    "proposal_feedback_coverage.{} references ids outside current score_lift_backlog {}: {}",
                    field,
                    backlog.review_pass_id,
                    unknown.join(", ")
                ),
            });
        }
    }

    if let Some(summary) = captured_output_json(captured_outputs, "proposal_revision_summary") {
        let source_review_pass_id = summary
            .get("source_review_pass_id")
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .unwrap_or_default();
        if !source_review_pass_id.is_empty() && source_review_pass_id != backlog.review_pass_id {
            issues.push(ProposalWriterBacklogValidationIssue {
                output_name: "proposal_revision_summary".to_string(),
                validation_error: format!(
                    "proposal_revision_summary.source_review_pass_id={} must match current score_lift_backlog.review_pass_id={}",
                    source_review_pass_id, backlog.review_pass_id
                ),
            });
        }

        let stale_ids = stale_backlog_ids_in_strings(
            summary
                .get("blocking_changes_resolved")
                .and_then(serde_json::Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(serde_json::Value::as_str),
            backlog,
        );
        if !stale_ids.is_empty() {
            issues.push(ProposalWriterBacklogValidationIssue {
                output_name: "proposal_revision_summary".to_string(),
                validation_error: format!(
                    "proposal_revision_summary.blocking_changes_resolved references stale blocker ids outside current score_lift_backlog {}: {}",
                    backlog.review_pass_id,
                    stale_ids.join(", ")
                ),
            });
        }
    }

    if let Some(proposal) = captured_output_json(captured_outputs, "proposal_current") {
        let stale_ids = stale_backlog_ids_in_strings(
            proposal
                .get("reviewer_feedback_resolution")
                .and_then(serde_json::Value::as_object)
                .and_then(|resolution| resolution.get("addressed_blockers"))
                .and_then(serde_json::Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(serde_json::Value::as_str),
            backlog,
        );
        if !stale_ids.is_empty() {
            issues.push(ProposalWriterBacklogValidationIssue {
                output_name: "proposal_current".to_string(),
                validation_error: format!(
                    "proposal_current.reviewer_feedback_resolution.addressed_blockers references stale blocker ids outside current score_lift_backlog {}: {}",
                    backlog.review_pass_id,
                    stale_ids.join(", ")
                ),
            });
        }
    }

    issues
}

fn proposal_current_freeze_readiness_issue(
    captured_outputs: &[CapturedOutput],
    workspace_root: &str,
) -> Result<Option<ProposalWriterBacklogValidationIssue>> {
    let Some(output) = captured_output(captured_outputs, "proposal_current") else {
        return Ok(None);
    };
    let Some(bytes) = output.machine_bytes.as_deref() else {
        return Ok(None);
    };
    let failures = crate::rollout_contract_preflight::proposal_current_freeze_readiness_failures(
        bytes,
        std::path::Path::new(&output.declared.target_path),
        workspace_root,
    )?;
    if failures.is_empty() {
        return Ok(None);
    }
    Ok(Some(ProposalWriterBacklogValidationIssue {
        output_name: "proposal_current".to_string(),
        validation_error: format!(
            "proposal_current must satisfy implementation-freeze readiness before implementation approval: {}",
            failures.join(", ")
        ),
    }))
}

struct ExecutionDiscoveryMetrics {
    acp_pre_initialize_local_latency_ms: Option<u64>,
    acp_initialize_latency_ms: Option<u64>,
    acp_session_new_latency_ms: Option<u64>,
    acp_prompt_duration_ms: Option<u64>,
    acp_pre_prompt_metadata_latency_ms: Option<u64>,
    acp_pre_prompt_metadata_timeout: bool,
    acp_pre_prompt_metadata_digest_bytes: u64,
    acp_expected_output_spec_count: usize,
    acp_control_plane_manifest_latency_ms: Option<u64>,
    acp_git_changed_files_latency_ms: Option<u64>,
    acp_git_manifest_status: Option<String>,
    acp_exact_output_acceptance_latency_ms: Option<u64>,
    acp_exact_output_acceptance_timeout: bool,
    acp_exact_output_aggregate_bytes: u64,
    acp_exact_output_aggregate_cap_hit: bool,
    acp_legacy_broad_discovery_policy: String,
    acp_legacy_broad_discovery_used: bool,
    acp_discovery_override_status: String,
    acp_legacy_broad_discovery_truncation_reason: Option<String>,
    acp_resume_discovery_warning: Option<String>,
    acp_cap_validation_sample_size: Option<u64>,
    acp_cap_validation_p90_output_bytes: Option<u64>,
    acp_cap_validation_p90_aggregate_bytes: Option<u64>,
}

fn discovery_diagnostics_for_execution_result(
    agent_exec_id: domain::ids::AgentExecutionId,
    decisions: &[OutputDiscoveryDecision],
    pre_prompt_expected_outputs: &[PrePromptExpectedOutputMetadata],
    bounded_meta_root_discovery: Option<domain::discovery::BoundedMetaRootDiscovery>,
    metrics: ExecutionDiscoveryMetrics,
    now: chrono::DateTime<chrono::Utc>,
) -> AgentExecutionDiscoveryDiagnostics {
    let acp_meta_root_discovery_latency_ms = bounded_meta_root_discovery
        .as_ref()
        .and_then(|discovery| discovery.latency_ms);
    let payload = DiscoveryDiagnosticsV1 {
        schema_version: DISCOVERY_DIAGNOSTICS_V1_SCHEMA_VERSION.to_string(),
        agent_execution_id: agent_exec_id.to_string(),
        decisions: decisions.to_vec(),
        pre_prompt_expected_outputs: pre_prompt_expected_outputs.to_vec(),
        legacy_broad_discovery_used: metrics.acp_legacy_broad_discovery_used,
        bounded_meta_root_discovery,
        git_manifest_status: metrics.acp_git_manifest_status.clone(),
        resume_warnings: metrics
            .acp_resume_discovery_warning
            .iter()
            .cloned()
            .collect(),
        warnings: Vec::new(),
        generated_at: now,
        acp_pre_initialize_local_latency_ms: metrics.acp_pre_initialize_local_latency_ms,
        acp_initialize_latency_ms: metrics.acp_initialize_latency_ms,
        acp_session_new_latency_ms: metrics.acp_session_new_latency_ms,
        acp_prompt_duration_ms: metrics.acp_prompt_duration_ms,
        acp_pre_prompt_metadata_latency_ms: metrics.acp_pre_prompt_metadata_latency_ms,
        acp_pre_prompt_metadata_timeout: Some(metrics.acp_pre_prompt_metadata_timeout),
        acp_pre_prompt_metadata_digest_bytes: Some(metrics.acp_pre_prompt_metadata_digest_bytes),
        acp_expected_output_spec_count: Some(metrics.acp_expected_output_spec_count as u64),
        acp_control_plane_manifest_latency_ms: metrics.acp_control_plane_manifest_latency_ms,
        acp_exact_output_acceptance_latency_ms: metrics.acp_exact_output_acceptance_latency_ms,
        acp_meta_root_discovery_latency_ms,
        acp_git_changed_files_latency_ms: metrics.acp_git_changed_files_latency_ms,
        acp_expected_outputs_found_count: None,
        acp_expected_outputs_missing_count: None,
        acp_expected_outputs_stale_count: None,
        acp_expected_outputs_rejected_count: None,
        acp_meta_discovery_truncated: None,
        acp_meta_discovery_truncation_reason: None,
        acp_legacy_broad_discovery_policy: Some(metrics.acp_legacy_broad_discovery_policy),
        acp_legacy_broad_discovery_used: Some(metrics.acp_legacy_broad_discovery_used),
        acp_git_manifest_status: metrics.acp_git_manifest_status,
        acp_resume_discovery_warning: metrics.acp_resume_discovery_warning,
        acp_discovery_schema_version: Some(DISCOVERY_DIAGNOSTICS_V1_SCHEMA_VERSION.to_string()),
        acp_discovery_override_status: Some(metrics.acp_discovery_override_status),
        acp_missing_required_output_count: None,
        acp_rejected_output_count: None,
        acp_stale_output_count: None,
        acp_exact_output_acceptance_timeout: Some(metrics.acp_exact_output_acceptance_timeout),
        acp_exact_output_aggregate_bytes: Some(metrics.acp_exact_output_aggregate_bytes),
        acp_exact_output_aggregate_cap_hit: Some(metrics.acp_exact_output_aggregate_cap_hit),
        acp_cap_validation_sample_size: metrics.acp_cap_validation_sample_size,
        acp_cap_validation_p90_output_bytes: metrics.acp_cap_validation_p90_output_bytes,
        acp_cap_validation_p90_aggregate_bytes: metrics.acp_cap_validation_p90_aggregate_bytes,
        acp_legacy_broad_discovery_timeout_ms: Some(5_000),
        acp_legacy_broad_discovery_truncation_reason: metrics
            .acp_legacy_broad_discovery_truncation_reason,
        acp_reconciliation_pending: Some(false),
    };
    AgentExecutionDiscoveryDiagnostics::from_payload(payload, now)
}

fn legacy_broad_discovery_policy_name(
    policy: domain::discovery::LegacyBroadDiscoveryPolicy,
) -> String {
    match policy {
        domain::discovery::LegacyBroadDiscoveryPolicy::Disabled => "disabled".to_string(),
        domain::discovery::LegacyBroadDiscoveryPolicy::WorkflowOptIn => {
            "workflow_opt_in".to_string()
        }
    }
}

fn legacy_broad_discovery_truncation_reason(
    snapshot: Option<&domain::discovery::LegacyBroadDiscoverySnapshot>,
) -> Option<String> {
    let snapshot = snapshot?;
    if snapshot.timed_out {
        Some("timeout".to_string())
    } else if snapshot.truncated_by_file_cap {
        Some("file_cap".to_string())
    } else if snapshot.truncated_by_file_size {
        Some("per_file_bytes".to_string())
    } else if snapshot.truncated_by_total_bytes {
        Some("total_bytes".to_string())
    } else {
        None
    }
}

fn load_p053_cap_validation_metrics(
    workspace_root: &str,
) -> (Option<u64>, Option<u64>, Option<u64>) {
    let path = std::path::Path::new(workspace_root).join(
        "docs/evidence/053-bounded-acp-artifact-discovery-and-startup-latency/cap-validation.json",
    );
    let Ok(raw) = std::fs::read_to_string(path) else {
        return (None, None, None);
    };
    let Ok(value) = serde_json::from_str::<serde_json::Value>(&raw) else {
        return (None, None, None);
    };
    (
        value["sampled_execution_ids"]
            .as_array()
            .map(|items| items.len() as u64),
        value["per_output_bytes_p90"].as_u64(),
        value["aggregate_bytes_p90"].as_u64(),
    )
}

fn session_reuse_reason_for_policy_decision(decision: &SessionPolicyDecision) -> String {
    match decision.disposition {
        domain::session::SessionReuseDisposition::Fresh => "legacy_unknown".to_string(),
        domain::session::SessionReuseDisposition::Reused => "same_family_within_run".to_string(),
        domain::session::SessionReuseDisposition::ReusedAfterResume => {
            "budget_guardrail".to_string()
        }
        domain::session::SessionReuseDisposition::FreshAfterReset => "operator_reset".to_string(),
        domain::session::SessionReuseDisposition::FreshAfterInvalidation => {
            "generation_superseded".to_string()
        }
        domain::session::SessionReuseDisposition::FreshAfterBudget => {
            "budget_guardrail".to_string()
        }
        domain::session::SessionReuseDisposition::FreshAfterCompaction => {
            "budget_guardrail".to_string()
        }
        domain::session::SessionReuseDisposition::FreshAfterTransportError => {
            "transport_error".to_string()
        }
        domain::session::SessionReuseDisposition::FreshAfterTimeout => "timeout".to_string(),
        domain::session::SessionReuseDisposition::FreshSessionRequired => {
            match decision.session_reset_reason.as_deref() {
                Some("provider_mismatch") | Some("binding_fingerprint_changed") => {
                    "provider_mismatch".to_string()
                }
                Some("policy_forbid")
                | Some("scope_none_requires_fresh_session")
                | Some("invocation_owner_changed") => "policy_forbid".to_string(),
                _ => "policy_forbid".to_string(),
            }
        }
        domain::session::SessionReuseDisposition::UnverifiableSessionHistory => {
            "unverifiable_history".to_string()
        }
    }
}

fn observed_failure_classification_for_execution_result(
    result_status: &AgentStatus,
    transcript_text: Option<&str>,
) -> Option<RuntimeFailureClassification> {
    if *result_status != AgentStatus::Failed {
        return None;
    }
    transcript_text.map(|text| classify_observation(observation_from_acp_error_message(text)))
}

fn output_contract_repair_skip_classification(
    result_status: &AgentStatus,
    transcript_text: Option<&str>,
    runtime_receipt: Option<&acp::AcpRuntimeReceipt>,
) -> Option<RuntimeFailureClassification> {
    if *result_status != AgentStatus::Failed {
        return None;
    }
    if runtime_receipt
        .and_then(|receipt| receipt.failure_phase.as_deref())
        .is_some_and(|phase| phase == "provider_quota")
    {
        return Some(classify_observation(
            crate::failure_classifier::RuntimeFailureObservation::ProviderQuota {
                retry_after: transcript_text
                    .map(observation_from_acp_error_message)
                    .and_then(|observation| match observation {
                        crate::failure_classifier::RuntimeFailureObservation::ProviderQuota {
                            retry_after,
                        } => retry_after,
                        _ => None,
                    }),
            },
        ));
    }
    if let Some(classification) =
        observed_failure_classification_for_execution_result(result_status, transcript_text)
    {
        if classification_skips_output_contract_repair(&classification) {
            return Some(classification);
        }
    }
    observed_failure_classification_for_execution_result(result_status, transcript_text)
        .filter(|classification| classification.failure_kind == AgentFailureKind::ProviderQuota)
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct MalformedChainworksOutputDiagnostic {
    output_name: String,
    target_path: String,
    subtype: &'static str,
    parser_error: String,
    raw_payload_size: usize,
}

fn malformed_chainworks_output_diagnostic(
    captured_text: &str,
    declared_outputs: &[DeclaredOutput],
) -> Option<MalformedChainworksOutputDiagnostic> {
    if !captured_text.contains("CHAINWORKS_OUTPUT") {
        return None;
    }
    let marker = captured_text.find("\"CHAINWORKS_OUTPUT\"")?;
    let parser_error = chainworks_output_parse_error(captured_text, marker)?;
    let declared = declared_outputs.iter().find(|output| {
        captured_text.contains(&output.target_path) || captured_text.contains(&output.output_name)
    })?;
    Some(MalformedChainworksOutputDiagnostic {
        output_name: declared.output_name.clone(),
        target_path: declared.target_path.clone(),
        subtype: "malformed_json_contract_output",
        parser_error,
        raw_payload_size: captured_text.len(),
    })
}

fn chainworks_output_parse_error(captured_text: &str, marker: usize) -> Option<String> {
    let mut starts: Vec<usize> = captured_text[..marker]
        .match_indices('{')
        .map(|(idx, _)| idx)
        .collect();
    starts.push(marker);
    starts.into_iter().rev().find_map(|start| {
        let candidate = captured_text[start..].trim();
        if candidate.is_empty() {
            return None;
        }
        match serde_json::from_str::<serde_json::Value>(candidate) {
            Ok(value) if value.get("CHAINWORKS_OUTPUT").is_some() => None,
            Ok(_) => None,
            Err(error) => Some(error.to_string()),
        }
    })
}

fn classify_malformed_chainworks_output_when_capture_exists(
    validation: &mut TaskValidationSummary,
    completion_capture: &acp::AcpCompletionTextCaptureMetadata,
    transcript_text: Option<&str>,
    discovered_artifacts: &[acp::DiscoveredArtifact],
    declared_outputs: &[DeclaredOutput],
) {
    if !discovered_artifacts.is_empty()
        || validation.failure_class
            != Some(domain::validation::ValidationFailureClass::NoOutputProduced)
    {
        return;
    }
    let captured_text = completion_capture
        .captured_text
        .as_deref()
        .or(transcript_text)
        .unwrap_or_default();
    if !captured_text.contains("\"CHAINWORKS_OUTPUT\"")
        && !captured_text.contains("CHAINWORKS_OUTPUT")
    {
        return;
    }

    let diagnostic = malformed_chainworks_output_diagnostic(captured_text, declared_outputs);
    let message = diagnostic.as_ref().map_or_else(
        || {
            "malformed CHAINWORKS_OUTPUT envelope was present in provider final text, but no declared output could be extracted; retry/repair should request a valid JSON output envelope only".to_string()
        },
        |diagnostic| {
            format!(
                "{}: malformed CHAINWORKS_OUTPUT JSON for declared output `{}` at canonical target `{}`; parser_error={}; retry/repair should return one valid JSON object using canonical target path keys",
                diagnostic.subtype,
                diagnostic.output_name,
                diagnostic.target_path,
                diagnostic.parser_error
            )
        },
    );
    validation.failure_class =
        Some(domain::validation::ValidationFailureClass::InvalidRequiredOutputs);
    validation.failure_summary = Some(message.to_string());
    validation.raw_output_exists = true;
    let payload_size = diagnostic
        .as_ref()
        .map(|diagnostic| diagnostic.raw_payload_size)
        .unwrap_or_else(|| captured_text.len());
    for result in &mut validation.output_results {
        if result.status != domain::validation::ValidationStatus::Passed {
            let applies_to_result = diagnostic
                .as_ref()
                .is_none_or(|diagnostic| diagnostic.output_name == result.output_name);
            if applies_to_result {
                result.validation_error = Some(message.to_string());
            }
            if result.raw_payload_size == 0 {
                result.raw_payload_size = payload_size;
            }
        }
    }
}

fn validation_failure_is_malformed_chainworks_output(
    record: &domain::validation::ValidationFailureRecord,
) -> bool {
    record.failure_class == domain::validation::ValidationFailureClass::InvalidRequiredOutputs
        && (record
            .failure_summary
            .contains("malformed_json_contract_output")
            || record.output_results.iter().any(|result| {
                result
                    .validation_error
                    .as_deref()
                    .is_some_and(|error| error.contains("malformed_json_contract_output"))
            }))
}

fn redact_runtime_message(message: &str) -> String {
    let mut scrubbed = message.to_string();
    for (name, value) in std::env::vars() {
        let key = name.to_ascii_lowercase();
        if value.len() >= 6
            && (key.contains("token")
                || key.contains("api_key")
                || key.contains("apikey")
                || key.contains("secret")
                || key.contains("password"))
        {
            scrubbed = scrubbed.replace(&value, "[redacted]");
        }
    }

    let tokens: Vec<&str> = scrubbed.split_whitespace().collect();
    let mut redacted = Vec::with_capacity(tokens.len());
    let mut redact_next = false;
    for token in tokens {
        let lower = token.to_ascii_lowercase();
        let normalized = lower.trim_matches(|c: char| matches!(c, '"' | '\'' | ',' | ';'));
        if redact_next {
            redacted.push("[redacted]".to_string());
            redact_next = false;
            continue;
        }

        if normalized == "bearer" {
            redacted.push(token.to_string());
            redact_next = true;
            continue;
        }

        if matches!(
            normalized.trim_end_matches(':'),
            "token" | "api_key" | "apikey" | "secret" | "password"
        ) {
            redacted.push(token.to_string());
            redact_next = true;
            continue;
        }

        if normalized.ends_with("bearer") || normalized.contains("authorization:bearer") {
            redacted.push(token.to_string());
            redact_next = true;
            continue;
        }

        if let Some(redacted_assignment) = redact_sensitive_assignment(token) {
            redacted.push(redacted_assignment);
            continue;
        }

        if normalized.starts_with("sk-")
            || normalized.starts_with("ghp_")
            || normalized.contains("/.ssh/")
            || normalized.ends_with("/id_rsa")
            || normalized.contains("/id_rsa")
            || normalized.ends_with(".env")
            || normalized.contains("/.env")
        {
            redacted.push("[redacted]".to_string());
            continue;
        }

        redacted.push(token.to_string());
    }
    redacted.join(" ")
}

fn redact_sensitive_assignment(token: &str) -> Option<String> {
    let lower = token.to_ascii_lowercase();
    let separator = token.find('=').or_else(|| token.find(':'))?;
    if separator + 1 >= token.len() {
        return None;
    }
    let key = &lower[..separator];
    let sensitive = key.contains("token")
        || key.contains("api_key")
        || key.contains("apikey")
        || key.contains("secret")
        || key.contains("password")
        || key.contains("authorization");
    if !sensitive {
        return None;
    }
    Some(format!("{}[redacted]", &token[..=separator]))
}

fn declared_machine_artifact_name<'a>(declared: &'a DeclaredOutput) -> &'a str {
    declared
        .schema
        .as_ref()
        .and_then(|schema| schema.normalized_artifact_name.as_deref())
        .unwrap_or(declared.output_name.as_str())
}

fn extract_contract_status_from_file(contract_id: &str, path: &str) -> Result<Option<String>> {
    let bytes = std::fs::read(path)?;
    let value: serde_json::Value = serde_json::from_slice(&bytes)?;
    if contract_id == IMPLEMENTATION_SELF_ASSESSMENT_V2_CONTRACT_ID {
        let summary = parse_implementation_self_assessment_v2(
            &value,
            ContractParseContext {
                declared_contract_id: Some(IMPLEMENTATION_SELF_ASSESSMENT_V2_CONTRACT_ID.into()),
                canonical_artifact_path: IMPLEMENTATION_SELF_ASSESSMENT_ARTIFACT_PATH.into(),
                raw_artifact_path: Some(path.to_string()),
                ..ContractParseContext::default()
            },
        );
        return Ok(Some(summary.status.to_string()));
    }
    let field_name = if contract_id == "audit_report_v1" {
        "implementation_status"
    } else {
        "status"
    };
    Ok(value
        .get(field_name)
        .or_else(|| value.get("status"))
        .and_then(|value| value.as_str())
        .map(str::to_string))
}

fn raw_status_from_artifact_path(path: &str) -> String {
    extract_contract_status_from_file("", path)
        .ok()
        .flatten()
        .unwrap_or_else(|| "unknown".to_string())
}

fn infer_artifact_format_from_content(content: &[u8]) -> (ArtifactFormat, &'static str) {
    if serde_json::from_slice::<serde_json::Value>(content).is_ok() {
        (ArtifactFormat::Json, "json")
    } else if std::str::from_utf8(content).is_ok() {
        (ArtifactFormat::Report, "txt")
    } else {
        (ArtifactFormat::Json, "bin")
    }
}

fn sanitize_artifact_name_for_path(name: &str) -> String {
    let sanitized: String = name
        .chars()
        .map(|c| match c {
            '/' | '\\' | ':' | '\0' => '_',
            _ => c,
        })
        .collect();
    if sanitized.is_empty() {
        "artifact".to_string()
    } else {
        sanitized
    }
}

fn normalize_steward_provider(provider: &str) -> String {
    match provider {
        "claude_acp" | "claude_agent_acp" => "claude".to_string(),
        "codex_acp" => "codex".to_string(),
        "gemini_cli_acp" | "gemini_acp" => "gemini".to_string(),
        "auggie_acp" => "auggie".to_string(),
        "junie_acp" => "junie".to_string(),
        other => other.to_string(),
    }
}

fn steward_expected_output_paths(
    catalog: &AgentCatalogFile,
    agent: &AgentEntry,
    meta_root: &std::path::Path,
) -> Vec<String> {
    agent
        .outputs
        .as_deref()
        .unwrap_or_default()
        .iter()
        .map(|output| steward_artifact_path(catalog, output, meta_root))
        .collect()
}

fn steward_artifact_path(
    catalog: &AgentCatalogFile,
    artifact_name: &str,
    meta_root: &std::path::Path,
) -> String {
    let meta_root = meta_root.to_string_lossy();
    catalog
        .artifacts
        .as_ref()
        .and_then(|artifacts| artifacts.get(artifact_name))
        .map(|template| {
            template
                .replace("${CHAINWORKS_META_ROOT:-.chainworks}", &meta_root)
                .replace("${CHAINWORKS_META_ROOT}", &meta_root)
                .replace("$CHAINWORKS_META_ROOT", &meta_root)
        })
        .unwrap_or_else(|| {
            meta_root.as_ref().to_string() + "/" + &sanitize_artifact_name_for_path(artifact_name)
        })
}

fn build_steward_agent_prompt(
    catalog: &AgentCatalogFile,
    agent: &AgentEntry,
    invocation: &crate::steward::service::StewardAgentInvocation,
    expected_output_paths: &[String],
) -> String {
    let mut parts = Vec::new();
    if let Some(prompt) = agent
        .prompt
        .as_deref()
        .map(str::trim)
        .filter(|p| !p.is_empty())
    {
        parts.push(format!("## System Instructions\n{prompt}"));
        parts.push("---".to_string());
    }
    if let Some(skill_ref) = agent.skill_ref.as_deref() {
        if let Some(skill) = catalog
            .skills
            .as_ref()
            .and_then(|skills| skills.get(skill_ref))
        {
            if let Some(description) = skill.description.as_deref() {
                parts.push(format!(
                    "## Skill: {skill_ref}\nRole: {}\n{}",
                    agent.skill_role.as_deref().unwrap_or("default"),
                    description
                ));
            }
        }
    }
    parts.push(format!(
        "## Steward Active-Catalog IO\nAgent ID: {}\nCHAINWORKS_META_ROOT: {}\nRead inputs and write outputs under this root. Do not write outside it.",
        agent.id,
        invocation.chainworks_meta_root.display()
    ));
    if let Some(inputs) = agent.inputs.as_deref() {
        let inputs = inputs
            .iter()
            .map(|input| steward_artifact_path(catalog, input, &invocation.chainworks_meta_root))
            .collect::<Vec<_>>()
            .join("\n- ");
        parts.push(format!("Input artifact paths:\n- {inputs}"));
    }
    if !expected_output_paths.is_empty() {
        parts.push(format!(
            "Required output artifact paths:\n- {}",
            expected_output_paths.join("\n- ")
        ));
    }
    parts.join("\n\n")
}

impl BackgroundExecutor {
    pub fn with_continuation_readback(
        mut self,
        config: crate::run_carry_forward::readback::ReadbackConfig,
    ) -> Self {
        self.continuation_readback = config;
        self
    }
    async fn begin_executor_transaction(
        &self,
        operation_name: &'static str,
        idempotency_key: impl Into<String>,
    ) -> Result<db::writer::QueuedTransaction> {
        self.db_writer
            .begin_immediate_transaction(
                class_a_operation(operation_name, WriteLane::CriticalBarrier, idempotency_key),
                operation_name,
            )
            .await
    }

    pub fn new(
        pool: SqlitePool,
        work_queue: WorkQueue,
        orchestrator: Arc<Orchestrator>,
        acp: Arc<AcpRuntimeManager>,
        events: EventSender,
    ) -> Self {
        acp.set_xcode_runtime_observation_sink(Arc::new(DbXcodeRuntimeObservationSink {
            pool: pool.clone(),
            events: events.clone(),
        }));
        acp.set_prompt_progress_sink(Arc::new(DbAcpPromptProgressSink {
            pool: pool.clone(),
            events: events.clone(),
        }));
        acp.set_provider_launch_gate(Arc::new(DbAcpProviderLaunchGate { pool: pool.clone() }));
        let db_writer = Arc::new(DbWriter::new(pool.clone()));
        Self {
            pool,
            work_queue,
            orchestrator,
            acp,
            events,
            steward_runtime_inputs: None,
            db_writer,
            terminal_invoke_recovery_last_sweep: Arc::new(Mutex::new(None)),
            continuation_readback: Default::default(),
        }
    }

    pub fn new_with_steward_runtime_inputs(
        pool: SqlitePool,
        work_queue: WorkQueue,
        orchestrator: Arc<Orchestrator>,
        acp: Arc<AcpRuntimeManager>,
        events: EventSender,
        steward_runtime_inputs: Arc<crate::steward::config::StewardRuntimeInputs>,
    ) -> Self {
        Self::new_with_steward_runtime_inputs_and_db_writer(
            pool,
            work_queue,
            orchestrator,
            acp,
            events,
            steward_runtime_inputs,
            None,
        )
    }

    pub fn new_with_steward_runtime_inputs_and_db_writer(
        pool: SqlitePool,
        work_queue: WorkQueue,
        orchestrator: Arc<Orchestrator>,
        acp: Arc<AcpRuntimeManager>,
        events: EventSender,
        steward_runtime_inputs: Arc<crate::steward::config::StewardRuntimeInputs>,
        db_writer: Option<Arc<DbWriter>>,
    ) -> Self {
        acp.set_xcode_runtime_observation_sink(Arc::new(DbXcodeRuntimeObservationSink {
            pool: pool.clone(),
            events: events.clone(),
        }));
        acp.set_prompt_progress_sink(Arc::new(DbAcpPromptProgressSink {
            pool: pool.clone(),
            events: events.clone(),
        }));
        acp.set_provider_launch_gate(Arc::new(DbAcpProviderLaunchGate { pool: pool.clone() }));
        let db_writer = db_writer.unwrap_or_else(|| Arc::new(DbWriter::new(pool.clone())));
        Self {
            pool,
            work_queue,
            orchestrator,
            acp,
            events,
            steward_runtime_inputs: Some(steward_runtime_inputs),
            db_writer,
            terminal_invoke_recovery_last_sweep: Arc::new(Mutex::new(None)),
            continuation_readback: Default::default(),
        }
    }

    async fn record_output_contract_repair_event(
        &self,
        policy_decision: Option<&SessionPolicyDecision>,
        event_type: domain::session::SessionEventType,
        details: serde_json::Value,
        run_id: RunId,
        stage_id: &str,
        agent_id: &str,
    ) {
        let Some(decision) = policy_decision else {
            return;
        };
        let event = domain::session::SessionEvent {
            id: uuid::Uuid::new_v4().to_string(),
            lineage_id: decision.lineage.id.clone(),
            generation_id: decision.generation.id.clone(),
            event_type,
            recorded_at: chrono::Utc::now(),
            details_json: Some(details.to_string()),
        };
        if let Err(error) = sessions::insert_event(&self.pool, &event).await {
            warn!(
                run_id = %run_id,
                stage_id = %stage_id,
                agent_id = %agent_id,
                session_generation_id = %decision.generation.id,
                error = %error,
                "Failed to persist output contract repair session event"
            );
        } else {
            let _ = self
                .events
                .send(domain::events::DomainEvent::SessionEventRecorded { run_id });
        }
    }

    async fn record_code_writer_completion_event(
        &self,
        policy_decision: Option<&SessionPolicyDecision>,
        event_type: domain::session::SessionEventType,
        mut details: serde_json::Value,
        run_id: RunId,
        stage_id: &str,
        agent_id: &str,
    ) {
        let Some(decision) = policy_decision else {
            return;
        };
        if let Some(details) = details.as_object_mut() {
            details.insert(
                "session_generation_id".to_string(),
                serde_json::Value::String(decision.generation.id.clone()),
            );
        }
        self.record_output_contract_repair_event(
            Some(decision),
            event_type,
            details,
            run_id,
            stage_id,
            agent_id,
        )
        .await;
    }

    fn p086_lead_auto_json_str<'a>(value: &'a serde_json::Value, key: &str) -> Option<&'a str> {
        value.get(key).and_then(serde_json::Value::as_str)
    }

    fn p086_lead_auto_json_string_array(value: &serde_json::Value, key: &str) -> Vec<String> {
        value
            .get(key)
            .and_then(serde_json::Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(serde_json::Value::as_str)
                    .map(str::trim)
                    .filter(|item| !item.is_empty())
                    .map(ToOwned::to_owned)
                    .collect()
            })
            .unwrap_or_default()
    }

    fn p086_lead_auto_decision_targets_code_writer(
        artifact_json: &serde_json::Value,
    ) -> Option<(&serde_json::Value, &str)> {
        if Self::p086_lead_auto_json_str(artifact_json, "schema_version")
            != Some("lead_continuation_decision_v1")
            || Self::p086_lead_auto_json_str(artifact_json, "artifact_kind")
                != Some("lead_continuation_decision")
        {
            return None;
        }
        let payload = artifact_json.get("payload")?;
        if Self::p086_lead_auto_json_str(payload, "schema_version")
            != Some("lead_continuation_decision_v1")
            || Self::p086_lead_auto_json_str(payload, "decision") != Some("continue")
            || Self::p086_lead_auto_json_str(payload, "agent_id") != Some("code_writer")
        {
            return None;
        }
        let target_agent_execution_id =
            Self::p086_lead_auto_json_str(payload, "agent_execution_id")?;
        Some((payload, target_agent_execution_id))
    }

    fn p086_lead_auto_payload_valid_for_target(
        artifact_json: &serde_json::Value,
        payload: &serde_json::Value,
        target: &db::repos::agent_work_continuations::ContinuationEligibilityInfo,
        instruction_sha256: &str,
    ) -> Option<&'static str> {
        for (key, expected) in [
            ("run_id", target.run_id.as_str()),
            ("stage_execution_id", target.stage_execution_id.as_str()),
            ("agent_execution_id", target.agent_execution_id.as_str()),
        ] {
            if Self::p086_lead_auto_json_str(artifact_json, key) != Some(expected)
                || Self::p086_lead_auto_json_str(payload, key) != Some(expected)
            {
                return Some("lead_auto_artifact_target_mismatch");
            }
        }
        if let Some(expected_session) = target.session_generation_id.as_deref() {
            if Self::p086_lead_auto_json_str(payload, "session_generation_id")
                != Some(expected_session)
            {
                return Some("lead_auto_session_generation_mismatch");
            }
        }
        let Some(instruction) = Self::p086_lead_auto_json_str(payload, "continuation_instruction")
            .filter(|value| !value.trim().is_empty())
        else {
            return Some("lead_auto_instruction_missing");
        };
        let computed = sha256_hex_digest(instruction.as_bytes());
        if Self::p086_lead_auto_json_str(payload, "continuation_instruction_sha256")
            != Some(instruction_sha256)
            || computed != instruction_sha256
        {
            return Some("lead_auto_instruction_hash_mismatch");
        }
        let safety = payload.get("safety_checks");
        for key in [
            "no_release_side_effect",
            "no_unresolved_effect_ledger",
            "same_worktree_required",
        ] {
            if safety
                .and_then(|value| value.get(key))
                .and_then(serde_json::Value::as_bool)
                != Some(true)
            {
                return Some("lead_auto_safety_check_failed");
            }
        }
        None
    }

    fn p086_lead_auto_capability_allows(
        catalog_snapshot_json: Option<&str>,
        trigger_kind: &str,
        live_session_present: bool,
    ) -> Result<bool> {
        let Some(raw_catalog) = catalog_snapshot_json else {
            return Ok(false);
        };
        let catalog: serde_json::Value = serde_json::from_str(raw_catalog)
            .context("parse frozen catalog snapshot for P086 lead_auto")?;
        let Some(agent) = catalog["agents"].as_array().and_then(|agents| {
            agents
                .iter()
                .find(|agent| agent["id"].as_str() == Some("code_writer"))
        }) else {
            return Ok(false);
        };
        let capability = &agent["continuation_capability"];
        if capability["enabled"].as_bool() != Some(true) {
            return Ok(false);
        }
        let trigger_allowed = capability["allowed_triggers"]
            .as_array()
            .is_some_and(|items| items.iter().any(|item| item.as_str() == Some(trigger_kind)));
        if !trigger_allowed {
            return Ok(false);
        }
        let live = &capability["live_handle_continuation"];
        let live_enabled = live["enabled"].as_bool() == Some(true);
        let require_live_session = live["require_live_session"].as_bool().unwrap_or(true);
        Ok(live_enabled && (!require_live_session || live_session_present))
    }

    fn p086_forbidden_stage_kind(
        logical_stage_id: Option<&str>,
        stage_type: Option<&str>,
    ) -> Option<&'static str> {
        let stage = format!(
            "{} {}",
            logical_stage_id.unwrap_or_default(),
            stage_type.unwrap_or_default()
        )
        .to_ascii_lowercase();
        for (needle, reason) in [
            ("release", "release"),
            ("publish", "publish"),
            ("git_push", "git_push"),
            ("git-push", "git_push"),
            ("upload", "upload"),
            ("distribution", "distribution"),
            ("distribute", "distribution"),
            ("connect", "upload"),
        ] {
            if stage.contains(needle) {
                return Some(reason);
            }
        }
        None
    }

    async fn maybe_admit_p086_lead_auto_continuation(
        &self,
        run: &domain::run::Run,
        producer_agent_execution_id: domain::ids::AgentExecutionId,
        persisted_artifacts: &[Artifact],
    ) -> Result<()> {
        for artifact in persisted_artifacts {
            let bytes = match tokio::fs::read(&artifact.file_path).await {
                Ok(bytes) => bytes,
                Err(error) => {
                    warn!(
                        artifact_id = %artifact.id,
                        path = %artifact.file_path,
                        error = %error,
                        "P086 lead_auto skipped unreadable candidate artifact"
                    );
                    continue;
                }
            };
            let artifact_sha256 = sha256_hex_digest(&bytes);
            if let Some(recorded) = artifact.checksum_sha256.as_deref() {
                let normalized = recorded.strip_prefix("sha256:").unwrap_or(recorded);
                if normalized != artifact_sha256 {
                    warn!(
                        artifact_id = %artifact.id,
                        "P086 lead_auto skipped artifact with mismatched checksum"
                    );
                    continue;
                }
            }
            let artifact_json: serde_json::Value = match serde_json::from_slice(&bytes) {
                Ok(value) => value,
                Err(_) => continue,
            };
            let Some((payload, target_agent_execution_id)) =
                Self::p086_lead_auto_decision_targets_code_writer(&artifact_json)
            else {
                continue;
            };

            let Some(target) = db::repos::agent_work_continuations::check_eligibility(
                &self.pool,
                target_agent_execution_id,
            )
            .await?
            else {
                warn!(
                    artifact_id = %artifact.id,
                    target_agent_execution_id,
                    "P086 lead_auto rejected ineligible target"
                );
                continue;
            };
            if !matches!(target.agent_status.as_str(), "completed" | "failed") {
                continue;
            }
            let instruction = Self::p086_lead_auto_json_str(payload, "continuation_instruction")
                .unwrap_or_default()
                .trim()
                .to_string();
            let instruction_sha256 = sha256_hex_digest(instruction.as_bytes());
            if let Some(reason) = Self::p086_lead_auto_payload_valid_for_target(
                &artifact_json,
                payload,
                &target,
                &instruction_sha256,
            ) {
                warn!(
                    artifact_id = %artifact.id,
                    target_agent_execution_id,
                    failure_reason = reason,
                    "P086 lead_auto decision failed validation"
                );
                continue;
            }
            if !Self::p086_lead_auto_capability_allows(
                target.catalog_snapshot_json.as_deref(),
                "lead_auto",
                target.session_generation_id.is_some() && target.provider_session_id.is_some(),
            )? {
                continue;
            }
            if Self::p086_forbidden_stage_kind(
                target.logical_stage_id.as_deref(),
                target.stage_type.as_deref(),
            )
            .is_some()
            {
                continue;
            }
            if db::repos::agent_work_continuations::has_unresolved_side_effects_for_stage(
                &self.pool,
                &target.run_id,
                &target.stage_execution_id,
            )
            .await?
                || db::repos::agent_work_continuations::has_pending_approval_for_run(
                    &self.pool,
                    &target.run_id,
                )
                .await?
            {
                continue;
            }

            let blockers = Self::p086_lead_auto_json_string_array(payload, "known_blockers");
            let max_turns = payload
                .get("max_turns")
                .and_then(serde_json::Value::as_i64)
                .unwrap_or(1);
            let max_wall_clock_seconds = payload
                .get("max_wall_clock_seconds")
                .and_then(serde_json::Value::as_i64)
                .unwrap_or(900);
            let request_context = serde_json::json!({
                "run_id": target.run_id,
                "stage_execution_id": target.stage_execution_id,
                "session_generation_id": target.session_generation_id,
                "provider_session_id": target.provider_session_id,
                "operator_instruction": instruction,
                "max_turns": max_turns,
                "max_wall_clock_seconds": max_wall_clock_seconds,
                "blockers": blockers,
                "lead_reason": Self::p086_lead_auto_json_str(payload, "reason"),
                "expected_next_work": Self::p086_lead_auto_json_string_array(payload, "expected_next_work"),
                "known_completed_work": Self::p086_lead_auto_json_string_array(payload, "known_completed_work"),
                "stop_conditions": Self::p086_lead_auto_json_string_array(payload, "stop_conditions"),
                "continuation_capability_checked": true,
                "no_release_side_effect_stage": true,
                "no_unresolved_side_effects": true,
                "caller_principal_id": format!("lead_auto_agent:{producer_agent_execution_id}"),
                "caller_principal_class": "agent",
                "lead_decision_artifact_id": artifact.id.to_string(),
            });
            let decision_id =
                Self::p086_lead_auto_json_str(payload, "decision_id").unwrap_or("decision");
            let idempotency_scope = target.agent_execution_id.clone();
            let idempotency_key = format!(
                "lead_auto:{}:{}:{}",
                artifact.id, decision_id, instruction_sha256
            );
            let caller_principal_id = format!("lead_auto_agent:{producer_agent_execution_id}");
            let fingerprint = p086_canonical_request_fingerprint(
                &target.agent_execution_id,
                &target.run_id,
                &target.stage_execution_id,
                &caller_principal_id,
                "live_handle_continuation",
                "lead_auto",
                &idempotency_scope,
                &idempotency_key,
                Some(&artifact.id.to_string()),
                Some(&artifact_sha256),
                Some(&instruction_sha256),
                Some(&request_context),
            );
            let continuation_id = uuid::Uuid::new_v4().to_string();
            let command_journal_id = uuid::Uuid::new_v4().to_string();
            let now = chrono::Utc::now().to_rfc3339();
            let admission = db::repos::agent_work_continuations::ContinuationAdmission {
                continuation_id: continuation_id.clone(),
                command_journal_id,
                run_id: target.run_id.clone(),
                stage_execution_id: target.stage_execution_id.clone(),
                agent_execution_id: target.agent_execution_id.clone(),
                mode: "live_handle_continuation".to_string(),
                trigger_kind: "lead_auto".to_string(),
                idempotency_scope,
                idempotency_key,
                request_fingerprint_sha256: fingerprint,
                lead_decision_artifact_id: Some(artifact.id.to_string()),
                lead_decision_artifact_sha256: Some(artifact_sha256),
                continuation_instruction_sha256: Some(instruction_sha256),
                budget_json: Some(serde_json::to_string(&request_context)?),
                caller_principal_id,
                caller_surface: "engine".to_string(),
                caller_principal_class: "agent".to_string(),
                caller_tool: "lead_auto_orchestration".to_string(),
                created_at: now,
            };
            let payload_json = serde_json::to_string(&serde_json::json!({
                "command": "agents.continue_work",
                "agent_execution_id": target.agent_execution_id,
                "run_id": target.run_id,
                "stage_execution_id": target.stage_execution_id,
                "session_generation_id": request_context["session_generation_id"],
                "provider_session_id": request_context["provider_session_id"],
                "continuation_mode": "live_handle_continuation",
                "mode": "live_handle_continuation",
                "trigger_kind": "lead_auto",
                "idempotency_key": admission.idempotency_key.as_str(),
                "lead_decision_artifact_id": admission.lead_decision_artifact_id.as_deref(),
                "operator_instruction": request_context["operator_instruction"],
                "max_turns": max_turns,
                "max_wall_clock_seconds": max_wall_clock_seconds,
                "blockers": request_context["blockers"]
            }))?;
            match db::repos::agent_work_continuations::admit_continuation_atomic(
                &self.pool,
                &admission,
                &payload_json,
            )
            .await?
            {
                db::repos::agent_work_continuations::AtomicAdmissionOutcome::Accepted => {
                    let work_item = WorkItem {
                        id: uuid::Uuid::new_v4().to_string(),
                        kind: WorkItemKind::ProcessContinuation,
                        payload_json: serde_json::to_string(&serde_json::json!({
                            "continuation_id": continuation_id,
                            "agent_execution_id": target.agent_execution_id,
                            "run_id": target.run_id,
                            "mode": "live_handle_continuation"
                        }))
                        .unwrap_or_default(),
                        status: WorkItemStatus::Pending,
                        run_id: None,
                        stage_id: None,
                        created_at: chrono::Utc::now(),
                        scheduled_at: chrono::Utc::now(),
                        attempt_count: 0,
                        last_error: None,
                    };
                    if let Err(error) = work_items::enqueue(&self.pool, &work_item).await {
                        warn!(
                            continuation_id = %continuation_id,
                            error = %error,
                            "P086 lead_auto admission succeeded but ProcessContinuation enqueue failed"
                        );
                    } else {
                        info!(
                            run_id = %run.id,
                            continuation_id = %continuation_id,
                            target_agent_execution_id,
                            lead_decision_artifact_id = %artifact.id,
                            "P086 lead_auto admitted and enqueued ProcessContinuation"
                        );
                    }
                }
                db::repos::agent_work_continuations::AtomicAdmissionOutcome::Replay(existing) => {
                    debug!(
                        continuation_id = %existing.id,
                        target_agent_execution_id,
                        "P086 lead_auto admission replayed existing continuation"
                    );
                }
                db::repos::agent_work_continuations::AtomicAdmissionOutcome::IdempotencyConflict
                | db::repos::agent_work_continuations::AtomicAdmissionOutcome::AlreadyRunning(_)
                | db::repos::agent_work_continuations::AtomicAdmissionOutcome::LeadAutoLimitExceeded { .. }
                | db::repos::agent_work_continuations::AtomicAdmissionOutcome::Saturated { .. } => {}
            }
        }
        Ok(())
    }

    pub async fn persist_implementation_self_assessment_summary_if_applicable(
        &self,
        artifact: &domain::artifact::Artifact,
    ) -> Result<()> {
        if artifact.contract_id
            != domain::artifact_contracts::IMPLEMENTATION_SELF_ASSESSMENT_V2_CONTRACT_ID
            && artifact.name != "implementation_self_assessment"
            && artifact.name != "implementation_self_assessment_v2"
        {
            return Ok(());
        }

        let bytes = std::fs::read(&artifact.file_path).with_context(|| {
            format!(
                "read implementation self-assessment artifact {}",
                artifact.file_path
            )
        })?;
        let context = domain::artifact_contracts::ContractParseContext {
            run_id: artifact.run_id.to_string(),
            declared_contract_id: Some(artifact.contract_id.clone()),
            canonical_artifact_path:
                domain::artifact_contracts::IMPLEMENTATION_SELF_ASSESSMENT_ARTIFACT_PATH.into(),
            raw_artifact_path: Some(artifact.file_path.clone()),
            artifact_created_at: Some(artifact.created_at),
            v2_generation_seen_for_run: true,
            ..domain::artifact_contracts::ContractParseContext::default()
        };
        let summary = match serde_json::from_slice::<serde_json::Value>(&bytes) {
            Ok(value) => {
                domain::artifact_contracts::parse_implementation_self_assessment_v2(&value, context)
            }
            Err(error) => {
                domain::artifact_contracts::invalid_implementation_self_assessment_summary(
                    context,
                    "malformed_json",
                    format!("artifact is not valid JSON: {error}"),
                    "",
                )
            }
        };
        artifact_contracts::persist_implementation_self_assessment_summary(
            &self.pool,
            artifact.run_id,
            artifact.id,
            &artifact.contract_id,
            &summary,
            artifact.created_at,
        )
        .await?;
        Ok(())
    }

    /// Start the background loop. Returns a JoinHandle.
    pub fn start(self: Arc<Self>) -> tokio::task::JoinHandle<()> {
        let housekeeping_executor = Arc::clone(&self);
        tokio::spawn(async move {
            housekeeping_executor
                .run_generated_state_housekeeping_loop()
                .await;
        });

        let mediation_expiry_executor = Arc::clone(&self);
        tokio::spawn(async move {
            mediation_expiry_executor
                .run_mediation_expiry_watchdog()
                .await;
        });

        let sweeper_executor = Arc::clone(&self);
        tokio::spawn(async move {
            sweeper_executor
                .run_continuation_admission_timeout_sweeper()
                .await;
        });

        let p080_reconciler = Arc::clone(&self);
        tokio::spawn(async move {
            p080_reconciler
                .run_p080_stale_execution_reconciliation_loop()
                .await;
        });

        tokio::spawn(async move {
            self.run_loop().await;
        })
    }

    /// P086: Periodically sweep accepted/queued/starting continuation rows older than
    /// MAX_ADMISSION_TO_START_SECONDS to failed with failure_reason=admission_timeout.
    async fn run_continuation_admission_timeout_sweeper(self: Arc<Self>) {
        use db::repos::agent_work_continuations::MAX_ADMISSION_TO_START_SECONDS;

        let interval = Duration::from_secs(
            std::env::var("P086_ADMISSION_TIMEOUT_SWEEP_INTERVAL_SECS")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(30),
        );

        info!(
            interval_secs = interval.as_secs(),
            max_admission_secs = MAX_ADMISSION_TO_START_SECONDS,
            "P086 continuation admission-timeout sweeper started"
        );

        loop {
            sleep(interval).await;
            match db::repos::agent_work_continuations::sweep_admission_timeouts(
                &self.pool,
                MAX_ADMISSION_TO_START_SECONDS,
            )
            .await
            {
                Ok(0) => {}
                Ok(swept) => {
                    tracing::warn!(swept, "P086 swept continuation rows to admission_timeout");
                    match db::repos::agent_work_continuations::list_terminal_missing_artifacts(
                        &self.pool, 100,
                    )
                    .await
                    {
                        Ok(rows) => {
                            for row in rows {
                                if let Err(err) =
                                    self.repair_p086_terminal_continuation_artifacts(&row).await
                                {
                                    tracing::warn!(
                                        continuation_id = %row.id,
                                        error = %err,
                                        "P086 failed to materialize terminal continuation artifacts after sweep"
                                    );
                                }
                            }
                        }
                        Err(err) => {
                            tracing::warn!(
                                error = %err,
                                "P086 failed to list terminal continuations missing artifacts"
                            );
                        }
                    }
                }
                Err(err) => {
                    tracing::warn!(
                        error = %err,
                        "P086 continuation admission-timeout sweep failed"
                    );
                }
            }
        }
    }

    /// P080 Phase 2b: Live-loop automatic stale execution reconciliation.
    ///
    /// Classifier/diagnose tick interval and per-tick limits.
    /// All runtime control is via the durable `p080_rollout_control_v1` table —
    /// no env-var override path; that was an extra-contract gate removed per
    /// audit finding (rollout_control is the single authoritative gate).
    const P080_LOOP_INTERVAL_SECS: u64 = 30;
    const P080_LOOP_MAX_PER_TICK: usize = 10;
    const P080_LOOP_TICK_DEADLINE_SECS: u64 = 20;

    /// Periodically classifies running executions and, when repair classes are
    /// promoted by rollout-control phase, requeues safe stale InvokeAgent rows.
    /// Classes that are not yet promoted still receive diagnose-only readback.
    ///
    /// Admission gate: the `acp_startup_stale` rollout_control row must be
    /// present and enabled (fail-closed: missing or disabled → skip repair).
    async fn run_p080_stale_execution_reconciliation_loop(self: Arc<Self>) {
        let interval = Duration::from_secs(Self::P080_LOOP_INTERVAL_SECS);
        let max_per_tick = Self::P080_LOOP_MAX_PER_TICK;
        let tick_deadline = Duration::from_secs(Self::P080_LOOP_TICK_DEADLINE_SECS);

        // live_disable is re-read on every tick inside p080_reconciliation_tick so
        // flipping the flag at runtime resumes the loop without a daemon restart.
        // Do NOT exit permanently here — fall through to the tick loop.

        info!(
            interval_secs = interval.as_secs(),
            max_per_tick,
            tick_deadline_secs = tick_deadline.as_secs(),
            "P080 stale-execution reconciliation loop started (rollout_control is the admission gate)"
        );

        loop {
            sleep(interval).await;

            let tick_result =
                tokio::time::timeout(tick_deadline, self.p080_reconciliation_tick(max_per_tick))
                    .await;
            match tick_result {
                Ok(changed) => {
                    if changed > 0 {
                        info!(changed, "P080 live loop tick reconciled stale executions");
                    }
                }
                Err(_) => {
                    warn!(
                        deadline_secs = tick_deadline.as_secs(),
                        "P080 reconciliation tick exceeded deadline; backpressure applied"
                    );
                }
            }
        }
    }

    /// Single reconciliation tick: classify running executions, auto-repair
    /// phase-promoted safe classes, and emit `diagnosed` events for remaining
    /// stale rows whose repair class is not yet promoted. Returns the number of
    /// rows repaired or diagnosed this tick.
    ///
    /// MISSING-002 fix: detection_only independently enables the classifier and
    /// heartbeat upserts; acp_startup_stale gates only the reconciliation-event
    /// emission.  Phase 1 (detection_only=on, acp_startup_stale=off) produces
    /// readback rows but no reconciliation events.
    async fn p080_reconciliation_tick(&self, max_per_tick: usize) -> usize {
        // SEC-HIGH-001 fix: live_disable is the global kill switch — check it FIRST.
        // Fail-closed: absent row is treated as disabled (kill switch state unknown).
        match db::repos::p080::get_rollout_control(&self.pool, "live_disable").await {
            Ok(Some(row)) if row.enabled => {
                info!("P080 live_disable active; skipping reconciliation tick");
                db::metrics::increment_counter_with_label(
                    "p080_reconciliation_deferred_total",
                    "live_disable",
                );
                return 0;
            }
            Ok(Some(_)) => {} // row present and disabled → proceed
            Ok(None) => {
                warn!("P080 live_disable rollout-control row absent; skipping tick (fail-closed)");
                db::metrics::increment_counter_with_label(
                    "p080_reconciliation_deferred_total",
                    "live_disable",
                );
                return 0;
            }
            Err(err) => {
                warn!(
                    error = %err,
                    "P080 failed to read live_disable rollout control; refusing tick (fail-closed)"
                );
                db::metrics::increment_counter_with_label(
                    "p080_reconciliation_deferred_total",
                    "live_disable",
                );
                return 0;
            }
        }

        // Fail-closed: detection_only row must be present and enabled before
        // writing any classifier output.
        let detection_enabled =
            match db::repos::p080::get_rollout_control(&self.pool, "detection_only").await {
                Ok(Some(row)) if row.enabled => true,
                _ => false,
            };
        if !detection_enabled {
            // detection_only not yet enabled maps to live_disable in the closed
            // p080_reconciliation_deferred_total reason vocabulary.
            db::metrics::increment_counter_with_label(
                "p080_reconciliation_deferred_total",
                "live_disable",
            );
            return 0;
        }

        // Refresh stale-detection classifier whenever detection_only is on.
        // This is now independent of whether acp_startup_stale is enabled,
        // satisfying the Phase 1 detection-only rollout requirement.
        match db::repos::p080::classify_and_upsert_running_executions(&self.pool).await {
            Ok(ref counts) if counts.total > 0 => {
                info!(
                    classified = counts.total,
                    acp_startup_stale = counts.acp_startup_stale,
                    acp_prompt_stale = counts.acp_prompt_stale,
                    scheduler_ownership_drift = counts.scheduler_ownership_drift,
                    helper_orphan_drift = counts.helper_orphan_drift,
                    release_side_effect_drift = counts.release_side_effect_drift,
                    warmup_pending = counts.warmup_pending,
                    "P080 classified running executions"
                );
                // Emit per-class detection metrics (proposal §7 table).
                // Labels: class (p080_stale_class), provider (closed set), work_kind (closed set).
                // Provider and work_kind are unknown in Phase 1 detection-only mode.
                for _ in 0..counts.acp_startup_stale {
                    db::metrics::increment_counter_with_label(
                        "stale_execution_detected_total",
                        "class=acp_startup_stale,provider=unknown,work_kind=unknown",
                    );
                }
                for _ in 0..counts.scheduler_ownership_drift {
                    db::metrics::increment_counter_with_label(
                        "stale_execution_detected_total",
                        "class=scheduler_ownership_drift,provider=unknown,work_kind=unknown",
                    );
                }
                for _ in 0..counts.acp_prompt_stale {
                    db::metrics::increment_counter_with_label(
                        "stale_execution_detected_total",
                        "class=acp_prompt_stale,provider=unknown,work_kind=unknown",
                    );
                }
                for _ in 0..counts.helper_orphan_drift {
                    db::metrics::increment_counter_with_label(
                        "stale_execution_detected_total",
                        "class=helper_orphan_drift,provider=unknown,work_kind=unknown",
                    );
                }
                for _ in 0..counts.release_side_effect_drift {
                    db::metrics::increment_counter_with_label(
                        "stale_execution_detected_total",
                        "class=release_side_effect_drift,provider=unknown,work_kind=unknown",
                    );
                }
            }
            Ok(_) => {}
            Err(err) => {
                warn!(error = %err, "P080 classifier failed; skipping diagnose this tick");
                db::metrics::increment_counter_with_label(
                    "stale_execution_classifier_error_total",
                    "classifier_db_error",
                );
                return 0;
            }
        }

        let mut reconciled = 0usize;
        match db::repos::p080::auto_repair_promoted_stale_rows(
            &self.pool,
            max_per_tick,
            "system:p080_reconciler",
        )
        .await
        {
            Ok(counts) => {
                if counts.repaired > 0 || counts.race_aborted > 0 || counts.failed > 0 {
                    info!(
                        repaired = counts.repaired,
                        race_aborted = counts.race_aborted,
                        failed = counts.failed,
                        skipped_not_promoted = counts.skipped_not_promoted,
                        "P080 live loop: auto repair pass completed for promoted classes"
                    );
                }
                reconciled += counts.repaired + counts.race_aborted;
            }
            Err(err) => {
                warn!(
                    error = %err,
                    "P080 live loop: auto repair pass failed; falling back to diagnose-only readback"
                );
                db::metrics::increment_counter_with_label(
                    "stale_execution_repair_failed_total",
                    "class=unknown,reason=dependency_read_failure",
                );
            }
        }

        // DEFECT-3 fix: per proposal §Phase0->Phase1 blast-radius cap (L623),
        // detection-only writes BOTH p080_readback_heartbeats_v1 AND
        // p080_reconciliation_events_v1 rows with decision=diagnosed, even when
        // individual repair classes (e.g. acp_startup_stale) remain disabled.
        // Read acp_startup_stale only to set rollout_disablement in the readback.
        let (acp_startup_stale_enabled, acp_startup_stale_phase) =
            match db::repos::p080::get_rollout_control(&self.pool, "acp_startup_stale").await {
                Ok(Some(row)) => (row.enabled, row.phase),
                Ok(None) => (false, "phase_0".to_string()),
                Err(err) => {
                    warn!(error = %err, "P080 failed to read acp_startup_stale rollout control; using class_disabled disablement");
                    (false, "phase_0".to_string())
                }
            };

        // Fetch stale_suspected rows for this class.
        let candidates = match db::repos::p080::list_readback_page(
            &self.pool,
            db::repos::p080::ReadbackFilter {
                stale_class: Some("acp_startup_stale".to_string()),
                ..Default::default()
            },
            max_per_tick,
        )
        .await
        {
            Ok(rows) => rows,
            Err(err) => {
                warn!(error = %err, "P080 failed to list stale_suspected rows");
                return 0;
            }
        };

        for row in &candidates {
            // Only diagnose rows still in stale_suspected state.
            let rb: serde_json::Value =
                serde_json::from_str(&row.readback_json).unwrap_or_default();
            let running_truth = rb["running_truth"].as_str().unwrap_or("unknown");
            if running_truth != "stale_suspected" {
                continue;
            }

            let now = chrono::Utc::now();
            let now_str = now.to_rfc3339();

            let predicate_hash = match db::repos::p080::compute_repair_predicate_hash(
                &self.pool,
                &row.run_id,
                &row.stage_id,
                &row.work_item_id,
                "acp_startup_stale",
            )
            .await
            {
                Ok(hash) => hash,
                Err(err) => {
                    warn!(
                        run_id = %row.run_id,
                        stage_id = %row.stage_id,
                        work_item_id = %row.work_item_id,
                        error = %err,
                        "P080 live loop: failed to compute diagnose predicate hash; skipping row"
                    );
                    continue;
                }
            };

            // rollout_disablement reflects whether repair is enabled for this class.
            // In detection-only mode (acp_startup_stale disabled), it is "class_disabled".
            // Once the class is promoted and enabled, it becomes "none".
            let rollout_disablement = if acp_startup_stale_enabled {
                "none"
            } else {
                "class_disabled"
            };

            // Diagnose fallback for rows that were not auto-repaired above:
            // running_truth stays stale_suspected and repair_action is diagnose_only.
            // repair_idempotency_key is NULL for diagnose_only per proposal §4.3 (L164-168).
            // Phase 3+: use daemon-keyed HMAC-SHA-256 truncated to p080-rik-<24 hex>.
            let diagnosed_readback = serde_json::json!({
                "schema_version": "p080_readback_v1",
                "run_id": row.run_id,
                "stage_id": row.stage_id,
                "work_item_id": row.work_item_id,
                "stale_class": "acp_startup_stale",
                "running_truth": "stale_suspected",
                "repair_action": "diagnose_only",
                "hold_reason": "none",
                "hold_age_seconds": null,
                "next_retry_or_backoff_time": null,
                "projection_updated_at": now_str,
                "projection_integrity": "valid",
                "executor_reregistration_state": "expected",
                "rollout_disablement": rollout_disablement,
                "side_effect_status": "not_applicable",
                "operator_message": "phase=metadata-only: diagnose_only pass, no actual ACP reset performed",
                "evidence_marker_hash": predicate_hash,
                "repair_idempotency_key": null
            });

            let event_id = uuid::Uuid::new_v4().to_string();

            // SEC-H-002 fix: write the reconciliation event and readback update
            // atomically so a partial failure cannot leave an orphaned event with
            // a stale readback (or a readback updated without a corresponding event).
            let diagnosed_readback_str =
                serde_json::to_string(&diagnosed_readback).unwrap_or_default();
            if let Err(err) = db::repos::p080::insert_event_and_upsert_readback_atomic(
                &self.pool,
                &event_id,
                &row.run_id,
                &row.stage_id,
                &row.work_item_id,
                "acp_startup_stale",
                "diagnose_only",
                "none",
                &predicate_hash,
                0,
                "diagnosed",
                "live_loop",
                "system:p080_reconciler",
                None, // diagnose_only: repair_idempotency_key is NULL per proposal §4.3
                &diagnosed_readback_str,
                &now_str,
            )
            .await
            {
                warn!(
                    run_id = %row.run_id, stage_id = %row.stage_id,
                    work_item_id = %row.work_item_id,
                    error = %err,
                    "P080 live loop: atomic event+readback write failed; skipping this row"
                );
                continue;
            }

            // Emit readback projection write metric per proposal §7 table.
            // Labels: lane (mcp|graphql|run_report|release_receipt), status (valid|stale|tamper_detected).
            db::metrics::increment_counter_with_label(
                "p080_reconciliation_readback_projection_total",
                "lane=mcp,status=valid",
            );

            info!(
                run_id = %row.run_id, stage_id = %row.stage_id,
                work_item_id = %row.work_item_id,
                event_id = %event_id,
                acp_startup_stale_enabled = %acp_startup_stale_enabled,
                acp_startup_stale_phase = %acp_startup_stale_phase,
                "P080 live loop: diagnosed acp_startup_stale execution (Phase 0/1/2 diagnose_only)"
            );
            reconciled += 1;
        }

        // Retire heartbeat rows for executions that have reached terminal states,
        // preventing stale diagnostic rows from accumulating indefinitely.
        match db::repos::p080::retire_terminal_heartbeats(&self.pool).await {
            Ok(n) if n > 0 => {
                info!(retired = n, "P080 retired terminal execution heartbeats");
            }
            Ok(_) => {}
            Err(err) => {
                warn!(error = %err, "P080 retire_terminal_heartbeats failed; continuing");
            }
        }

        reconciled
    }

    /// P086 Phase 2: Execute a single continuation row to completion.
    ///
    /// State machine: accepted → queued → starting → running → prompt_sent →
    ///   observing → worktree_observed → finalizing → succeeded | no_progress | failed.
    ///
    /// If the live ACP session is absent the row settles to no_progress immediately
    /// without any provider I/O, preserving the no-duplicate-send invariant.
    async fn persist_p086_continuation_json_artifact(
        &self,
        run: &domain::run::Run,
        stage_id: &str,
        agent_id: &str,
        provider: &str,
        model: Option<String>,
        agent_execution_id: &str,
        continuation_id: &str,
        name: &str,
        contract_id: &str,
        value: &serde_json::Value,
    ) -> anyhow::Result<(String, String)> {
        self.persist_p086_continuation_json_artifact_with_id(
            run,
            stage_id,
            agent_id,
            provider,
            model,
            agent_execution_id,
            continuation_id,
            name,
            contract_id,
            value,
            domain::ids::ArtifactId::new(),
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn persist_p086_continuation_json_artifact_with_id(
        &self,
        run: &domain::run::Run,
        stage_id: &str,
        agent_id: &str,
        provider: &str,
        model: Option<String>,
        agent_execution_id: &str,
        continuation_id: &str,
        name: &str,
        contract_id: &str,
        value: &serde_json::Value,
        artifact_id: domain::ids::ArtifactId,
    ) -> anyhow::Result<(String, String)> {
        let bytes = serde_json::to_vec_pretty(value)?;
        let checksum = sha256_digest(&bytes);
        let path = Path::new(&run.artifact_root)
            .join("continuations")
            .join(continuation_id)
            .join(format!("{name}-{artifact_id}.json"));
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).with_context(|| {
                format!(
                    "create P086 continuation artifact directory {}",
                    parent.display()
                )
            })?;
        }
        std::fs::write(&path, &bytes)
            .with_context(|| format!("write P086 continuation artifact {}", path.display()))?;

        let artifact = Artifact {
            id: artifact_id,
            run_id: run.id,
            stage_id: stage_id.to_string(),
            agent_id: agent_id.to_string(),
            name: name.to_string(),
            contract_id: contract_id.to_string(),
            format: ArtifactFormat::Json,
            file_path: path.to_string_lossy().into_owned(),
            checksum_sha256: Some(checksum),
            size_bytes: Some(bytes.len() as i64),
            provider: provider.to_string(),
            model,
            created_at: chrono::Utc::now(),
            is_pinned: false,
            report_kind: Some("p086_continuation".to_string()),
            report_version: Some(1),
            agent_execution_id: Some(agent_execution_id.to_string()),
        };
        artifacts::insert(&self.pool, &artifact).await?;
        let _ = self
            .events
            .send(domain::events::DomainEvent::ArtifactCreated {
                run_id: run.id,
                artifact_id: artifact.id,
            });
        Ok((
            artifact.id.to_string(),
            artifact.checksum_sha256.unwrap_or_default(),
        ))
    }

    fn p086_redacted_resurrection_attach_receipt(raw: &serde_json::Value) -> serde_json::Value {
        let mut redacted = raw.clone();
        redacted["requested_provider_session_id"] =
            serde_json::Value::String("[redacted]".to_string());
        redacted["actual_provider_session_id"] =
            serde_json::Value::String("[redacted]".to_string());
        redacted["managed_child_pid"] = serde_json::Value::Null;
        redacted["managed_process_group_id"] = serde_json::Value::Null;
        redacted["adapter_runtime_home_realpath"] = serde_json::Value::Null;
        redacted["adapter_runtime_home_dev_ino"] = serde_json::Value::Null;
        redacted["session_store_transcript_path"] = serde_json::Value::Null;
        redacted
    }

    async fn refresh_p086_resurrection_attach_receipt(
        &self,
        continuation_id: &str,
        attach_receipt_artifact_id: Option<&str>,
        raw_receipt_json: &serde_json::Value,
        written_at: &str,
    ) -> anyhow::Result<Option<String>> {
        db::repos::p086_resurrection_raw_receipts::upsert(
            &self.pool,
            continuation_id,
            &serde_json::to_string(raw_receipt_json)?,
            written_at,
        )
        .await?;

        let Some(artifact_id) = attach_receipt_artifact_id else {
            return Ok(None);
        };
        let artifact_uuid = uuid::Uuid::parse_str(artifact_id)
            .with_context(|| format!("parse P086 attach receipt artifact id {artifact_id}"))?;
        let Some(artifact) = artifacts::find_by_id(&self.pool, artifact_uuid.into()).await? else {
            return Ok(None);
        };
        let redacted = Self::p086_redacted_resurrection_attach_receipt(raw_receipt_json);
        let bytes = serde_json::to_vec_pretty(&redacted)?;
        let checksum = sha256_digest(&bytes);
        std::fs::write(&artifact.file_path, &bytes).with_context(|| {
            format!(
                "refresh P086 resurrection attach receipt artifact {}",
                artifact.file_path
            )
        })?;
        sqlx::query("UPDATE artifacts SET checksum_sha256 = ?1, size_bytes = ?2 WHERE id = ?3")
            .bind(&checksum)
            .bind(bytes.len() as i64)
            .bind(artifact_id)
            .execute(&self.pool)
            .await
            .context("refresh P086 attach receipt artifact metadata")?;
        Ok(Some(checksum))
    }

    fn p086_continuation_request_context(
        continuation: &domain::continuation::ContinuationRecord,
    ) -> serde_json::Value {
        continuation
            .budget_json
            .as_deref()
            .and_then(|raw| serde_json::from_str(raw).ok())
            .unwrap_or_else(|| serde_json::json!({}))
    }

    fn p086_continuation_prompt(
        continuation: &domain::continuation::ContinuationRecord,
        session_generation_id: &str,
        provider_session_id: Option<&str>,
        worktree_root: &str,
    ) -> String {
        let request_context = Self::p086_continuation_request_context(continuation);
        let operator_instruction = request_context
            .get("operator_instruction")
            .and_then(serde_json::Value::as_str)
            .filter(|value| !value.trim().is_empty())
            .unwrap_or("Continue the existing implementation session. Preserve the current worktree and address only the remaining continuation blockers.");
        let blockers: Vec<String> = request_context
            .get("blockers")
            .and_then(serde_json::Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(serde_json::Value::as_str)
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                    .map(ToOwned::to_owned)
                    .collect()
            })
            .unwrap_or_default();
        let blockers_text = if blockers.is_empty() {
            "- No explicit blocker list was supplied; inspect current artifacts and continue only if there is concrete remaining implementation work.".to_string()
        } else {
            blockers
                .iter()
                .map(|blocker| format!("- {blocker}"))
                .collect::<Vec<_>>()
                .join("\n")
        };
        let max_turns = request_context
            .get("max_turns")
            .and_then(serde_json::Value::as_i64)
            .unwrap_or(1);
        let max_wall_clock_seconds = request_context
            .get("max_wall_clock_seconds")
            .and_then(serde_json::Value::as_i64)
            .unwrap_or(900);
        let provider_session_id = provider_session_id.unwrap_or("unknown");
        let output_only = continuation.mode == "output_only_recovery";
        let mode_summary = if output_only {
            "You are recovering missing or malformed required outputs through an existing live ACP session. This is not a retry, source-editing pass, checkpoint rehydration, or fresh implementation attempt."
        } else {
            "You are continuing the same Chainworks agent execution through an existing live ACP session. This is not a retry, output-contract repair, or checkpoint rehydration."
        };
        let output_only_rule = if output_only {
            "- Output-only recovery is active: do not edit source files. Only create or correct required output artifacts."
        } else {
            "- Continue from the current worktree state; do not restart the task from scratch."
        };

        format!(
            "\
# P086 Continuation Mode Reset

{mode_summary}

## Runtime identity
- Run id: {run_id}
- Stage execution id: {stage_execution_id}
- Agent execution id: {agent_execution_id}
- Continuation id: {continuation_id}
- Request fingerprint sha256: {request_fingerprint_sha256}
- Prompt turn marker id: p086-prompt-turn:{continuation_id}:provider_session_attach
- Session generation id: {session_generation_id}
- Provider session id: {provider_session_id}
- Worktree root: {worktree_root}

## Operator instruction
{operator_instruction}

## Current blockers
{blockers_text}

## Bounds
- Maximum turns: {max_turns}
- Maximum wall-clock seconds: {max_wall_clock_seconds}

## Safety rules
{output_only_rule}
- Do not commit, push, release, publish, upload, or perform external side effects.
- Do not overwrite settled output truth unless the current continuation explicitly produces fresher evidence.
- If there is no concrete implementation progress to make, stop and report no progress with evidence.
- Keep output scoped to the existing agent execution and current continuation contract.",
            run_id = continuation.run_id,
            stage_execution_id = continuation.stage_execution_id,
            agent_execution_id = continuation.agent_execution_id,
            continuation_id = continuation.id,
            request_fingerprint_sha256 = continuation.request_fingerprint_sha256,
            session_generation_id = session_generation_id,
            provider_session_id = provider_session_id,
            worktree_root = worktree_root,
            mode_summary = mode_summary,
            operator_instruction = operator_instruction,
            blockers_text = blockers_text,
            max_turns = max_turns,
            max_wall_clock_seconds = max_wall_clock_seconds,
            output_only_rule = output_only_rule,
        )
    }

    fn p086_result_contains_all_correlation_terms(
        result: &acp::ExecutionResult,
        terms: &[&str],
    ) -> bool {
        let mut evidence = String::new();
        if let Some(transcript_text) = &result.transcript_text {
            evidence.push_str(transcript_text);
            evidence.push('\n');
        }
        for artifact in &result.discovered_artifacts {
            evidence.push_str(&String::from_utf8_lossy(&artifact.content));
            evidence.push('\n');
        }
        terms.iter().all(|term| evidence.contains(term))
    }

    async fn fail_close_p086_resurrection_attach_receipt_persistence(
        &self,
        run: &domain::run::Run,
        stage_id: &str,
        provider: &str,
        model: Option<String>,
        continuation: &domain::continuation::ContinuationRecord,
        session_generation_id: &str,
        worktree_root: Option<&str>,
    ) -> anyhow::Result<()> {
        let _ = self.acp.close_session(session_generation_id).await;
        db::repos::agent_work_continuations::update_resurrection_phase(
            &self.pool,
            &continuation.id,
            ResurrectionPhase::FailedClosed,
            None,
        )
        .await?;
        db::repos::agent_work_continuations::record_p086_continuation_metric_event(
            &self.pool,
            Some(&continuation.run_id),
            Some(&continuation.stage_execution_id),
            Some(&continuation.agent_execution_id),
            Some(&continuation.id),
            "provider_session_resurrection_attach_failure_total",
            serde_json::json!({
                "mode": continuation.mode,
                "failure_class": "attach_receipt_persist_failed",
                "outcome": "failed_closed"
            }),
            1,
        )
        .await?;
        db::repos::agent_work_continuations::update_continuation_status(
            &self.pool,
            &continuation.id,
            "failed",
            Some("attach_receipt_persist_failed"),
        )
        .await?;
        if let Err(error) = self
            .settle_p086_continuation_with_materialized_artifacts(
                run,
                stage_id,
                provider,
                model,
                continuation,
                "failed",
                Some("attach_receipt_persist_failed"),
                None,
                worktree_root,
                None,
            )
            .await
        {
            warn!(
                continuation_id = %continuation.id,
                error = %error,
                "P086 failed to materialize attach-receipt failure artifacts after fail-closed cleanup"
            );
        }
        Ok(())
    }

    async fn persist_p086_canonical_request_artifact(
        &self,
        run: &domain::run::Run,
        stage_id: &str,
        provider: &str,
        model: Option<String>,
        continuation: &domain::continuation::ContinuationRecord,
        session_generation_id: &str,
        worktree_root: &str,
    ) -> anyhow::Result<String> {
        let request_context = Self::p086_continuation_request_context(continuation);
        let caller_principal_id = request_context
            .get("caller_principal_id")
            .and_then(serde_json::Value::as_str)
            .filter(|value| !value.trim().is_empty())
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| {
                if continuation.trigger_kind == "lead_auto" {
                    "lead_auto_agent".to_string()
                } else {
                    "operator".to_string()
                }
            });
        let caller_principal_class = request_context
            .get("caller_principal_class")
            .and_then(serde_json::Value::as_str)
            .filter(|value| !value.trim().is_empty())
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| {
                if continuation.trigger_kind == "lead_auto" {
                    "agent".to_string()
                } else {
                    "operator".to_string()
                }
            });
        let payload = serde_json::json!({
            "command": "agents.continue_work",
            "idempotency_scope": continuation.idempotency_scope,
            "idempotency_key": continuation.idempotency_key,
            "request_fingerprint_sha256": continuation.request_fingerprint_sha256,
            "canonical_json_sha256": continuation.request_fingerprint_sha256,
            "run_id": continuation.run_id,
            "stage_execution_id": continuation.stage_execution_id,
            "agent_execution_id": continuation.agent_execution_id,
            "session_generation_id": session_generation_id,
            "trigger_kind": continuation.trigger_kind,
            "caller_principal_id": caller_principal_id,
            "caller_principal_class": caller_principal_class,
            "prompt_template_version": "p086_continuation_prompt_v1",
            "operator_instruction": request_context
                .get("operator_instruction")
                .and_then(serde_json::Value::as_str),
            "blockers": request_context
                .get("blockers")
                .cloned()
                .unwrap_or_else(|| serde_json::json!([])),
            "max_turns": request_context
                .get("max_turns")
                .and_then(serde_json::Value::as_i64)
                .unwrap_or(1),
            "max_wall_clock_seconds": request_context
                .get("max_wall_clock_seconds")
                .and_then(serde_json::Value::as_i64)
                .unwrap_or(900),
            "provider_session_id": request_context
                .get("provider_session_id")
                .and_then(serde_json::Value::as_str),
            "worktree_root": worktree_root,
            "runtime_profile_id": provider,
            "continuation_policy_version": "p086_phase2_worker_v1"
        });
        let artifact_json = serde_json::json!({
            "schema_version": "continuation_canonical_request_v1",
            "artifact_kind": "continuation_canonical_request",
            "run_id": continuation.run_id,
            "stage_execution_id": continuation.stage_execution_id,
            "agent_execution_id": continuation.agent_execution_id,
            "continuation_id": continuation.id,
            "created_at": chrono::Utc::now().to_rfc3339(),
            "redaction_tier": "partial",
            "retention_policy": "retain_with_run",
            "payload": payload
        });
        let (artifact_id, _) = self
            .persist_p086_continuation_json_artifact(
                run,
                stage_id,
                "code_writer",
                provider,
                model.clone(),
                &continuation.agent_execution_id,
                &continuation.id,
                "continuation_canonical_request",
                "continuation_canonical_request_v1",
                &artifact_json,
            )
            .await?;
        db::repos::agent_work_continuations::set_canonical_request_artifact(
            &self.pool,
            &continuation.id,
            &artifact_id,
        )
        .await?;
        Ok(artifact_id)
    }

    async fn settle_p086_continuation_with_materialized_artifacts(
        &self,
        run: &domain::run::Run,
        stage_id: &str,
        provider: &str,
        model: Option<String>,
        continuation: &domain::continuation::ContinuationRecord,
        terminal_status: &str,
        failure_reason: Option<&str>,
        provider_result: Option<&acp::ExecutionResult>,
        worktree_root: Option<&str>,
        output_only_source_baseline: Option<&serde_json::Value>,
    ) -> anyhow::Result<()> {
        let transcript_text_raw = provider_result
            .and_then(|result| result.transcript_text.as_deref())
            .unwrap_or_default();
        // SEC-P086-TRANSCRIPT-001: redact secrets (bearer tokens, API keys, local paths)
        // before persisting any transcript-derived text. Both transcript_preview and
        // tests_or_gates derive from this and would otherwise persist raw provider output.
        let transcript_text_owned = redact_runtime_message(transcript_text_raw);
        let transcript_text: &str = &transcript_text_owned;
        let created_at = chrono::Utc::now().to_rfc3339();

        let worktree_readback = Self::p086_worktree_readback(worktree_root);
        let changed_files = worktree_readback["changed_files"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        let final_source_snapshot = if continuation.mode == "output_only_recovery" {
            Some(Self::p086_output_only_source_snapshot(worktree_root))
        } else {
            None
        };
        let output_only_changed_source_files = if continuation.mode == "output_only_recovery" {
            if let Some(final_snapshot) = final_source_snapshot.as_ref() {
                Self::p086_output_only_changed_source_files_from_snapshots(
                    output_only_source_baseline,
                    final_snapshot,
                    &changed_files,
                )
            } else {
                Self::p086_output_only_changed_source_files(&changed_files)
            }
        } else {
            Self::p086_output_only_changed_source_files(&changed_files)
        };
        let baseline_source_entry_count = output_only_source_baseline
            .and_then(|baseline| baseline.get("entry_count"))
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(0);
        let final_source_entry_count = final_source_snapshot
            .as_ref()
            .and_then(|snapshot| snapshot.get("entry_count"))
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(0);
        let baseline_source_sha256 = output_only_source_baseline
            .and_then(|baseline| baseline.get("snapshot_sha256"))
            .and_then(serde_json::Value::as_str);
        let final_source_sha256 = final_source_snapshot
            .as_ref()
            .and_then(|snapshot| snapshot.get("snapshot_sha256"))
            .and_then(serde_json::Value::as_str);
        let output_only_source_proof = serde_json::json!({
            "proof_source": if output_only_source_baseline.is_some() {
                "source_snapshot_pre_post"
            } else {
                "git_status_short_final"
            },
            "baseline_source_entry_count": baseline_source_entry_count,
            "final_source_entry_count": final_source_entry_count,
            "baseline_source_sha256": baseline_source_sha256,
            "final_source_sha256": final_source_sha256,
            "baseline_changed_files_count": 0,
            "final_changed_files_count": changed_files.len(),
            "baseline_sha256": output_only_source_baseline
                .map(|baseline| sha256_digest(baseline.to_string().as_bytes())),
            "final_sha256": sha256_digest(worktree_readback.to_string().as_bytes())
        });
        let output_only_source_edit_violation = continuation.mode == "output_only_recovery"
            && !output_only_changed_source_files.is_empty();
        let effective_terminal_status = if output_only_source_edit_violation {
            "failed"
        } else {
            terminal_status
        };
        let effective_failure_reason = if output_only_source_edit_violation {
            Some("output_only_source_edit_violation")
        } else {
            failure_reason
        };
        let response_fingerprint = p086_continuation_response_hash(
            &continuation.id,
            effective_terminal_status,
            effective_failure_reason.or_else(|| {
                if transcript_text.is_empty() {
                    None
                } else {
                    Some("provider_transcript_captured")
                }
            }),
        );
        let tests_or_gates = Self::p086_extract_test_gate_lines(transcript_text);

        let worktree_readback_json = serde_json::json!({
            "schema_version": "worktree_continuation_readback_v1",
            "artifact_kind": "worktree_continuation_readback",
            "run_id": continuation.run_id,
            "stage_execution_id": continuation.stage_execution_id,
            "agent_execution_id": continuation.agent_execution_id,
            "continuation_id": continuation.id,
            "created_at": created_at,
            "redaction_tier": "partial",
            "retention_policy": "retain_with_run",
            "payload": worktree_readback
        });
        let (worktree_readback_artifact_id, _) = self
            .persist_p086_continuation_json_artifact(
                run,
                stage_id,
                "code_writer",
                provider,
                model.clone(),
                &continuation.agent_execution_id,
                &continuation.id,
                "worktree_continuation_readback",
                "worktree_continuation_readback_v1",
                &worktree_readback_json,
            )
            .await?;

        let evidence_bundle_json = serde_json::json!({
            "schema_version": "agent_continuation_evidence_bundle_v1",
            "artifact_kind": "agent_continuation_evidence_bundle",
            "run_id": continuation.run_id,
            "stage_execution_id": continuation.stage_execution_id,
            "agent_execution_id": continuation.agent_execution_id,
            "continuation_id": continuation.id,
            "created_at": created_at,
            "redaction_tier": "partial",
            "retention_policy": "retain_with_run",
            "payload": {
                "terminal_status": effective_terminal_status,
                "failure_reason": effective_failure_reason,
                "provider_status": provider_result.map(|result| result.status.to_string()),
                "reused_existing_session": provider_result.map(|result| result.reused_existing_session).unwrap_or(false),
                "session_generation_id": provider_result.and_then(|result| result.session_generation_id.clone()).or_else(|| continuation.budget_json.as_deref().and_then(|_| None)),
                "provider_session_id": provider_result.and_then(|result| result.provider_session_id.clone()),
                "changed_files": changed_files,
                "output_only": continuation.mode == "output_only_recovery",
                "source_edit_allowance": continuation.mode != "output_only_recovery",
                "changed_source_files": output_only_changed_source_files,
                "changed_source_files_count": output_only_changed_source_files.len(),
                "output_only_source_edit_violation": output_only_source_edit_violation,
                "output_only_source_proof": output_only_source_proof,
                "tests_or_gates": tests_or_gates,
                "transcript_bytes": transcript_text.as_bytes().len(),
                "transcript_sha256": if transcript_text.is_empty() { None } else { Some(sha256_digest(transcript_text.as_bytes())) },
                "worktree_readback_artifact_id": worktree_readback_artifact_id
            }
        });
        let (evidence_bundle_artifact_id, _) = self
            .persist_p086_continuation_json_artifact(
                run,
                stage_id,
                "code_writer",
                provider,
                model.clone(),
                &continuation.agent_execution_id,
                &continuation.id,
                "agent_continuation_evidence_bundle",
                "agent_continuation_evidence_bundle_v1",
                &evidence_bundle_json,
            )
            .await?;

        let response_artifact_uuid = domain::ids::ArtifactId::new();
        let response_artifact_id = response_artifact_uuid.to_string();
        let response_payload = serde_json::json!({
            "status": effective_terminal_status,
            "lifecycle_status": "terminal",
            "response_fingerprint_sha256": response_fingerprint,
            "response_artifact_id": response_artifact_id,
            "request_fingerprint_sha256": continuation.request_fingerprint_sha256,
            "provider_status": provider_result.map(|result| result.status.to_string()),
            "reused_existing_session": provider_result.map(|result| result.reused_existing_session).unwrap_or(false),
            "provider_session_id": provider_result.and_then(|result| result.provider_session_id.clone()),
            "session_generation_id": provider_result.and_then(|result| result.session_generation_id.clone()),
            "transcript_preview": if transcript_text.is_empty() { None } else { Some(transcript_text.chars().take(4096).collect::<String>()) },
            "transcript_bytes": transcript_text.as_bytes().len(),
            "transcript_sha256": if transcript_text.is_empty() { None } else { Some(sha256_digest(transcript_text.as_bytes())) }
        });

        let response_json = serde_json::json!({
            "schema_version": "continuation_response_snapshot_v1",
            "artifact_kind": "continuation_response_snapshot",
            "run_id": continuation.run_id,
            "stage_execution_id": continuation.stage_execution_id,
            "agent_execution_id": continuation.agent_execution_id,
            "continuation_id": continuation.id,
            "created_at": chrono::Utc::now().to_rfc3339(),
            "redaction_tier": "partial",
            "retention_policy": "retain_with_run",
            "payload": response_payload
        });
        let (response_artifact_id, _) = self
            .persist_p086_continuation_json_artifact_with_id(
                run,
                stage_id,
                "code_writer",
                provider,
                model.clone(),
                &continuation.agent_execution_id,
                &continuation.id,
                "continuation_response_snapshot",
                "continuation_response_snapshot_v1",
                &response_json,
                response_artifact_uuid,
            )
            .await?;

        let (result_name, result_contract, result_kind, result_payload) =
            if effective_terminal_status == "succeeded" {
                (
                    "continuation_result",
                    "continuation_result_v1",
                    "continuation_result",
                    serde_json::json!({
                        "summary": "P086 continuation settled as succeeded",
                        "changed_files": changed_files,
                        "changed_source_files": output_only_changed_source_files,
                        "changed_source_files_count": output_only_changed_source_files.len(),
                        "output_only_source_edit_violation": output_only_source_edit_violation,
                        "output_only_source_proof": output_only_source_proof,
                        "tests_or_gates": Self::p086_extract_test_gate_lines(transcript_text),
                        "response_fingerprint_sha256": response_fingerprint,
                        "provider_transcript_artifact_ids": [response_artifact_id]
                    }),
                )
            } else {
                (
                    "continuation_no_progress_report",
                    "continuation_no_progress_report_v1",
                    "continuation_no_progress_report",
                    serde_json::json!({
                        "no_progress_reason": effective_failure_reason.unwrap_or("provider_incomplete"),
                        "evidence": [effective_failure_reason.unwrap_or("provider_incomplete")],
                        "budget_spent": {"wall_clock_seconds": 0},
                        "changed_source_files": output_only_changed_source_files,
                        "changed_source_files_count": output_only_changed_source_files.len(),
                        "output_only_source_edit_violation": output_only_source_edit_violation,
                        "output_only_source_proof": output_only_source_proof,
                        "response_fingerprint_sha256": response_fingerprint,
                        "provider_transcript_artifact_ids": [response_artifact_id]
                    }),
                )
            };
        let result_json = serde_json::json!({
            "schema_version": result_contract,
            "artifact_kind": result_kind,
            "run_id": continuation.run_id,
            "stage_execution_id": continuation.stage_execution_id,
            "agent_execution_id": continuation.agent_execution_id,
            "continuation_id": continuation.id,
            "created_at": created_at,
            "redaction_tier": "partial",
            "retention_policy": "retain_with_run",
            "payload": result_payload
        });
        let (result_artifact_id, _) = self
            .persist_p086_continuation_json_artifact(
                run,
                stage_id,
                "code_writer",
                provider,
                model.clone(),
                &continuation.agent_execution_id,
                &continuation.id,
                result_name,
                result_contract,
                &result_json,
            )
            .await?;

        let continuation_report_json = serde_json::json!({
            "schema_version": "agent_continuation_report_v1",
            "artifact_kind": "agent_continuation_report",
            "run_id": continuation.run_id,
            "stage_execution_id": continuation.stage_execution_id,
            "agent_execution_id": continuation.agent_execution_id,
            "continuation_id": continuation.id,
            "created_at": chrono::Utc::now().to_rfc3339(),
            "redaction_tier": "partial",
            "retention_policy": "retain_with_run",
            "payload": {
                "status": effective_terminal_status,
                "failure_reason": effective_failure_reason,
                "mode": continuation.mode,
                "trigger_kind": continuation.trigger_kind,
                "canonical_request_artifact_id": continuation.canonical_request_artifact_id,
                "response_artifact_id": response_artifact_id,
                "result_or_no_progress_artifact_id": result_artifact_id,
                "evidence_bundle_artifact_id": evidence_bundle_artifact_id,
                "worktree_readback_artifact_id": worktree_readback_artifact_id,
                "changed_source_files": output_only_changed_source_files,
                "changed_source_files_count": output_only_changed_source_files.len(),
                "output_only_source_edit_violation": output_only_source_edit_violation,
                "response_fingerprint_sha256": response_fingerprint
            }
        });
        let (continuation_report_artifact_id, _) = self
            .persist_p086_continuation_json_artifact(
                run,
                stage_id,
                "code_writer",
                provider,
                model.clone(),
                &continuation.agent_execution_id,
                &continuation.id,
                "agent_continuation_report",
                "agent_continuation_report_v1",
                &continuation_report_json,
            )
            .await?;

        let settled = if effective_terminal_status == "cancelled" {
            db::repos::agent_work_continuations::settle_with_artifacts(
                &self.pool,
                &continuation.id,
                effective_terminal_status,
                effective_failure_reason,
                &response_artifact_id,
                &response_fingerprint,
                &result_artifact_id,
            )
            .await?
        } else {
            db::repos::agent_work_continuations::settle_with_artifacts_unless_cancelling(
                &self.pool,
                &continuation.id,
                effective_terminal_status,
                effective_failure_reason,
                &response_artifact_id,
                &response_fingerprint,
                &result_artifact_id,
            )
            .await?
        };
        let mut release_reason = if effective_terminal_status == "cancelled" {
            "cancelled"
        } else {
            "completed"
        };
        if settled == 0 && effective_terminal_status != "cancelled" {
            let latest =
                db::repos::agent_work_continuations::find_by_id(&self.pool, &continuation.id)
                    .await?;
            if latest.as_ref().map(|row| row.status.as_str()) == Some("cancelling") {
                db::repos::agent_work_continuations::insert_side_effect_ledger_row(
                    &self.pool,
                    &continuation.id,
                    &continuation.idempotency_key,
                    "provider_cancel",
                    4,
                    "committed",
                    Some(&continuation.request_fingerprint_sha256),
                    Some(
                        &serde_json::json!({
                            "schema_version": "p086_provider_cancel_observation_v1",
                            "continuation_id": continuation.id,
                            "reason": "cancelled_after_provider_send",
                            "provider_returned_before_cancel_close": provider_result.is_some(),
                            "observed_at": chrono::Utc::now().to_rfc3339()
                        })
                        .to_string(),
                    ),
                )
                .await?;
                db::repos::agent_work_continuations::settle_with_artifacts(
                    &self.pool,
                    &continuation.id,
                    "cancelled",
                    Some("cancelled_after_provider_send"),
                    &response_artifact_id,
                    &response_fingerprint,
                    &result_artifact_id,
                )
                .await?;
                release_reason = "cancelled";
            } else {
                anyhow::bail!(
                    "P086 terminal settlement affected no rows for continuation {}",
                    continuation.id
                );
            }
        }
        db::repos::agent_work_continuations::set_evidence_artifact_ids(
            &self.pool,
            &continuation.id,
            None,
            Some(&evidence_bundle_artifact_id),
            Some(&worktree_readback_artifact_id),
            Some(&continuation_report_artifact_id),
        )
        .await?;
        db::repos::agent_work_continuations::record_p086_continuation_metric_event(
            &self.pool,
            Some(&continuation.run_id),
            Some(&continuation.stage_execution_id),
            Some(&continuation.agent_execution_id),
            Some(&continuation.id),
            "continuation_settlement_total",
            serde_json::json!({
                "mode": continuation.mode,
                "trigger_kind": continuation.trigger_kind,
                "terminal_status": if release_reason == "cancelled" { "cancelled" } else { effective_terminal_status },
                "failure_reason": effective_failure_reason.unwrap_or("none")
            }),
            1,
        )
        .await?;
        if provider_result
            .map(|result| result.reused_existing_session)
            .unwrap_or(false)
        {
            db::repos::agent_work_continuations::record_p086_continuation_metric_event(
                &self.pool,
                Some(&continuation.run_id),
                Some(&continuation.stage_execution_id),
                Some(&continuation.agent_execution_id),
                Some(&continuation.id),
                "continuation_fresh_session_avoided_total",
                serde_json::json!({
                    "mode": continuation.mode,
                    "trigger_kind": continuation.trigger_kind,
                    "outcome": "reused_existing_session"
                }),
                1,
            )
            .await?;
        }
        db::repos::agent_work_continuations::record_p086_continuation_metric_event(
            &self.pool,
            Some(&continuation.run_id),
            Some(&continuation.stage_execution_id),
            Some(&continuation.agent_execution_id),
            Some(&continuation.id),
            "continuation_changed_files_total",
            serde_json::json!({
                "mode": continuation.mode,
                "trigger_kind": continuation.trigger_kind,
                "terminal_status": effective_terminal_status
            }),
            changed_files.len() as i64,
        )
        .await?;
        db::repos::agent_work_continuations::record_p086_continuation_metric_event(
            &self.pool,
            Some(&continuation.run_id),
            Some(&continuation.stage_execution_id),
            Some(&continuation.agent_execution_id),
            Some(&continuation.id),
            "continuation_tests_or_gates_total",
            serde_json::json!({
                "mode": continuation.mode,
                "trigger_kind": continuation.trigger_kind,
                "terminal_status": effective_terminal_status
            }),
            tests_or_gates.len() as i64,
        )
        .await?;
        let tests_passed_count = Self::p086_tests_passed_count(&tests_or_gates);
        if tests_passed_count > 0 {
            db::repos::agent_work_continuations::record_p086_continuation_metric_event(
                &self.pool,
                Some(&continuation.run_id),
                Some(&continuation.stage_execution_id),
                Some(&continuation.agent_execution_id),
                Some(&continuation.id),
                "continuation_tests_passed_total",
                serde_json::json!({
                    "mode": continuation.mode,
                    "trigger_kind": continuation.trigger_kind,
                    "terminal_status": terminal_status
                }),
                tests_passed_count,
            )
            .await?;
        }
        if terminal_status == "succeeded"
            && (!changed_files.is_empty() || tests_passed_count > 0 || !tests_or_gates.is_empty())
        {
            db::repos::agent_work_continuations::record_p086_continuation_metric_event(
                &self.pool,
                Some(&continuation.run_id),
                Some(&continuation.stage_execution_id),
                Some(&continuation.agent_execution_id),
                Some(&continuation.id),
                "continuation_useful_progress_total",
                serde_json::json!({
                    "mode": continuation.mode,
                    "trigger_kind": continuation.trigger_kind,
                    "terminal_status": terminal_status
                }),
                1,
            )
            .await?;
        }
        if let Some(validation_outcome) =
            Self::p086_followup_validation_outcome(terminal_status, &tests_or_gates)
        {
            db::repos::agent_work_continuations::record_p086_continuation_metric_event(
                &self.pool,
                Some(&continuation.run_id),
                Some(&continuation.stage_execution_id),
                Some(&continuation.agent_execution_id),
                Some(&continuation.id),
                "continuation_followup_validation_total",
                serde_json::json!({
                    "mode": continuation.mode,
                    "trigger_kind": continuation.trigger_kind,
                    "terminal_status": terminal_status,
                    "validation_outcome": validation_outcome
                }),
                1,
            )
            .await?;
        }
        if provider_result
            .map(|result| result.reused_existing_session)
            .unwrap_or(false)
        {
            let request_context = Self::p086_continuation_request_context(continuation);
            let (estimate_seconds, estimate_source) =
                Self::p086_fresh_retry_estimate_seconds(&request_context);
            if let Some(actual_seconds) =
                Self::p086_continuation_duration_seconds(&continuation.created_at, &created_at)
            {
                let saved_seconds = (estimate_seconds - actual_seconds).max(0);
                db::repos::agent_work_continuations::record_p086_continuation_metric_event(
                    &self.pool,
                    Some(&continuation.run_id),
                    Some(&continuation.stage_execution_id),
                    Some(&continuation.agent_execution_id),
                    Some(&continuation.id),
                    "continuation_time_saved_seconds",
                    serde_json::json!({
                        "mode": continuation.mode,
                        "trigger_kind": continuation.trigger_kind,
                        "estimate_source": estimate_source
                    }),
                    saved_seconds,
                )
                .await?;
            }
        }
        if let Some(result) = provider_result {
            if let Some(input_tokens) = result.usage.as_ref().and_then(|usage| usage.input_tokens) {
                db::repos::agent_work_continuations::record_p086_continuation_metric_event(
                    &self.pool,
                    Some(&continuation.run_id),
                    Some(&continuation.stage_execution_id),
                    Some(&continuation.agent_execution_id),
                    Some(&continuation.id),
                    "continuation_provider_session_budget_input_tokens_total",
                    serde_json::json!({
                        "mode": continuation.mode,
                        "trigger_kind": continuation.trigger_kind,
                        "budget_dimension": "input_tokens"
                    }),
                    input_tokens,
                )
                .await?;
            }
            if let Some(output_tokens) = result.usage.as_ref().and_then(|usage| usage.output_tokens)
            {
                db::repos::agent_work_continuations::record_p086_continuation_metric_event(
                    &self.pool,
                    Some(&continuation.run_id),
                    Some(&continuation.stage_execution_id),
                    Some(&continuation.agent_execution_id),
                    Some(&continuation.id),
                    "continuation_provider_session_budget_output_tokens_total",
                    serde_json::json!({
                        "mode": continuation.mode,
                        "trigger_kind": continuation.trigger_kind,
                        "budget_dimension": "output_tokens"
                    }),
                    output_tokens,
                )
                .await?;
            }
            if let Some(cached_input_tokens) = result
                .usage
                .as_ref()
                .and_then(|usage| usage.cached_input_tokens)
            {
                db::repos::agent_work_continuations::record_p086_continuation_metric_event(
                    &self.pool,
                    Some(&continuation.run_id),
                    Some(&continuation.stage_execution_id),
                    Some(&continuation.agent_execution_id),
                    Some(&continuation.id),
                    "continuation_provider_session_budget_cached_input_tokens_total",
                    serde_json::json!({
                        "mode": continuation.mode,
                        "trigger_kind": continuation.trigger_kind,
                        "budget_dimension": "cached_input_tokens"
                    }),
                    cached_input_tokens,
                )
                .await?;
            }
            if let Some(cost_cents) = result
                .usage
                .as_ref()
                .and_then(|usage| usage.cost_cents)
                .or(result.cost_cents)
            {
                db::repos::agent_work_continuations::record_p086_continuation_metric_event(
                    &self.pool,
                    Some(&continuation.run_id),
                    Some(&continuation.stage_execution_id),
                    Some(&continuation.agent_execution_id),
                    Some(&continuation.id),
                    "continuation_provider_session_budget_cost_cents_total",
                    serde_json::json!({
                        "mode": continuation.mode,
                        "trigger_kind": continuation.trigger_kind,
                        "budget_dimension": "cost_cents"
                    }),
                    cost_cents,
                )
                .await?;
            }
        }
        let _ = db::repos::agent_work_continuations::release_supervised_worker(
            &self.pool,
            &continuation.id,
            release_reason,
            None,
        )
        .await?;
        Ok(())
    }

    async fn settle_p086_cancelled_after_provider_return(
        &self,
        run: &domain::run::Run,
        stage_id: &str,
        provider: &str,
        model: Option<String>,
        continuation: &domain::continuation::ContinuationRecord,
        provider_result: Option<&acp::ExecutionResult>,
        worktree_root: Option<&str>,
    ) -> anyhow::Result<bool> {
        let latest =
            match db::repos::agent_work_continuations::find_by_id(&self.pool, &continuation.id)
                .await?
            {
                Some(row) => row,
                None => return Ok(false),
            };
        if latest.status != "cancelling" {
            return Ok(false);
        }

        db::repos::agent_work_continuations::insert_side_effect_ledger_row(
            &self.pool,
            &latest.id,
            &latest.idempotency_key,
            "provider_cancel",
            4,
            "committed",
            Some(&latest.request_fingerprint_sha256),
            Some(
                &serde_json::json!({
                    "schema_version": "p086_provider_cancel_observation_v1",
                    "continuation_id": latest.id,
                    "reason": "cancelled_after_provider_send",
                    "provider_returned_before_cancel_close": provider_result.is_some(),
                    "observed_at": chrono::Utc::now().to_rfc3339()
                })
                .to_string(),
            ),
        )
        .await?;

        self.settle_p086_continuation_with_materialized_artifacts(
            run,
            stage_id,
            provider,
            model,
            &latest,
            "cancelled",
            Some("cancelled_after_provider_send"),
            provider_result,
            worktree_root,
            None,
        )
        .await?;
        Ok(true)
    }

    fn p086_worktree_readback(worktree_root: Option<&str>) -> serde_json::Value {
        let Some(root) = worktree_root else {
            return serde_json::json!({
                "worktree_root": null,
                "git_status_available": false,
                "changed_files": [],
                "status_entries": [],
                "readback_failure": "worktree_root_missing"
            });
        };
        let output = Command::new("git")
            .arg("-C")
            .arg(root)
            .arg("status")
            .arg("--short")
            .output();
        match output {
            Ok(output) if output.status.success() => {
                let text = String::from_utf8_lossy(&output.stdout);
                let status_entries: Vec<_> = text
                    .lines()
                    .filter(|line| !line.trim().is_empty())
                    .map(|line| line.to_string())
                    .collect();
                let changed_files: Vec<_> = status_entries
                    .iter()
                    .filter_map(|line| line.get(3..).map(str::trim))
                    .filter(|path| !path.is_empty())
                    .map(|path| serde_json::Value::String(path.to_string()))
                    .collect();
                serde_json::json!({
                    "worktree_root": root,
                    "git_status_available": true,
                    "changed_files": changed_files,
                    "status_entries": status_entries
                })
            }
            Ok(output) => serde_json::json!({
                "worktree_root": root,
                "git_status_available": false,
                "changed_files": [],
                "status_entries": [],
                "readback_failure": String::from_utf8_lossy(&output.stderr).chars().take(2048).collect::<String>()
            }),
            Err(error) => serde_json::json!({
                "worktree_root": root,
                "git_status_available": false,
                "changed_files": [],
                "status_entries": [],
                "readback_failure": error.to_string()
            }),
        }
    }

    fn p086_output_only_changed_source_files(changed_files: &[serde_json::Value]) -> Vec<String> {
        changed_files
            .iter()
            .filter_map(|item| item.as_str())
            .map(Self::p086_normalize_changed_path)
            .filter(|path| Self::p086_is_source_path(path))
            .collect()
    }

    #[cfg(test)]
    fn p086_output_only_changed_source_files_since(
        baseline_changed_files: &[serde_json::Value],
        final_changed_files: &[serde_json::Value],
    ) -> Vec<String> {
        let baseline: HashSet<String> = baseline_changed_files
            .iter()
            .filter_map(|item| item.as_str())
            .map(Self::p086_normalize_changed_path)
            .collect();
        Self::p086_output_only_changed_source_files(final_changed_files)
            .into_iter()
            .filter(|path| !baseline.contains(path))
            .collect()
    }

    fn p086_output_only_source_snapshot(worktree_root: Option<&str>) -> serde_json::Value {
        let Some(root) = worktree_root else {
            return serde_json::json!({
                "schema_version": "p086_output_only_source_snapshot_v1",
                "snapshot_available": false,
                "unavailable_reason": "missing_worktree_root",
                "entry_count": 0,
                "entries": []
            });
        };
        let root_path = Path::new(root);
        let mut paths = Vec::new();
        let git_output = Command::new("git")
            .arg("-C")
            .arg(root)
            .arg("ls-files")
            .output();
        if let Ok(output) = git_output.as_ref() {
            if output.status.success() {
                for line in String::from_utf8_lossy(&output.stdout).lines() {
                    let path = Self::p086_normalize_changed_path(line);
                    if Self::p086_is_source_path(&path) {
                        paths.push(path);
                    }
                }
            }
        }
        let worktree_readback = Self::p086_worktree_readback(Some(root));
        if let Some(changed_files) = worktree_readback
            .get("changed_files")
            .and_then(serde_json::Value::as_array)
        {
            for path in Self::p086_output_only_changed_source_files(changed_files) {
                paths.push(path);
            }
        }
        paths.sort();
        paths.dedup();

        let entries: Vec<_> = paths
            .iter()
            .map(|path| Self::p086_output_only_source_snapshot_entry(root_path, path))
            .collect();
        let entries_value = serde_json::Value::Array(entries.clone());
        let snapshot_sha256 = sha256_digest(entries_value.to_string().as_bytes());
        serde_json::json!({
            "schema_version": "p086_output_only_source_snapshot_v1",
            "proof_source": "source_snapshot",
            "worktree_root": root,
            "snapshot_available": git_output
                .as_ref()
                .map(|output| output.status.success())
                .unwrap_or(false),
            "git_ls_files_available": git_output
                .as_ref()
                .map(|output| output.status.success())
                .unwrap_or(false),
            "entry_count": entries.len(),
            "max_file_bytes": MAX_P086_OUTPUT_ONLY_SOURCE_SNAPSHOT_BYTES,
            "entries": entries,
            "snapshot_sha256": snapshot_sha256
        })
    }

    fn p086_output_only_source_snapshot_entry(root: &Path, path: &str) -> serde_json::Value {
        let full_path = root.join(path);
        match std::fs::symlink_metadata(&full_path) {
            Ok(metadata) => {
                let modified_unix_ms = metadata
                    .modified()
                    .ok()
                    .and_then(|modified| modified.duration_since(UNIX_EPOCH).ok())
                    .map(|duration| duration.as_millis() as u64);
                if metadata.file_type().is_symlink() {
                    return serde_json::json!({
                        "path": path,
                        "kind": "symlink",
                        "size_bytes": metadata.len(),
                        "modified_unix_ms": modified_unix_ms,
                        "digest_available": false,
                        "content_sha256": serde_json::Value::Null
                    });
                }
                if !metadata.is_file() {
                    return serde_json::json!({
                        "path": path,
                        "kind": "non_file",
                        "size_bytes": metadata.len(),
                        "modified_unix_ms": modified_unix_ms,
                        "digest_available": false,
                        "content_sha256": serde_json::Value::Null
                    });
                }
                let content_sha256 = if metadata.len() <= MAX_P086_OUTPUT_ONLY_SOURCE_SNAPSHOT_BYTES
                {
                    std::fs::read(&full_path)
                        .ok()
                        .map(|bytes| sha256_digest(&bytes))
                } else {
                    None
                };
                serde_json::json!({
                    "path": path,
                    "kind": "file",
                    "size_bytes": metadata.len(),
                    "modified_unix_ms": modified_unix_ms,
                    "digest_available": content_sha256.is_some(),
                    "content_sha256": content_sha256
                })
            }
            Err(error) => serde_json::json!({
                "path": path,
                "kind": "missing_or_unreadable",
                "size_bytes": serde_json::Value::Null,
                "modified_unix_ms": serde_json::Value::Null,
                "digest_available": false,
                "content_sha256": serde_json::Value::Null,
                "read_error": error.to_string()
            }),
        }
    }

    fn p086_output_only_source_snapshot_signatures(
        snapshot: &serde_json::Value,
    ) -> BTreeMap<String, String> {
        let mut signatures = BTreeMap::new();
        if let Some(entries) = snapshot
            .get("entries")
            .and_then(serde_json::Value::as_array)
        {
            for entry in entries {
                let Some(path) = entry.get("path").and_then(serde_json::Value::as_str) else {
                    continue;
                };
                let signature = serde_json::json!({
                    "kind": entry.get("kind").cloned().unwrap_or(serde_json::Value::Null),
                    "size_bytes": entry.get("size_bytes").cloned().unwrap_or(serde_json::Value::Null),
                    "modified_unix_ms": entry.get("modified_unix_ms").cloned().unwrap_or(serde_json::Value::Null),
                    "digest_available": entry.get("digest_available").cloned().unwrap_or(serde_json::Value::Null),
                    "content_sha256": entry.get("content_sha256").cloned().unwrap_or(serde_json::Value::Null),
                })
                .to_string();
                signatures.insert(path.to_string(), signature);
            }
        }
        signatures
    }

    fn p086_output_only_changed_source_files_from_snapshots(
        baseline_snapshot: Option<&serde_json::Value>,
        final_snapshot: &serde_json::Value,
        final_changed_files: &[serde_json::Value],
    ) -> Vec<String> {
        let Some(baseline_snapshot) = baseline_snapshot else {
            return Self::p086_output_only_changed_source_files(final_changed_files);
        };
        if baseline_snapshot
            .get("snapshot_available")
            .and_then(serde_json::Value::as_bool)
            != Some(true)
        {
            return Self::p086_output_only_changed_source_files(final_changed_files);
        }
        let baseline = Self::p086_output_only_source_snapshot_signatures(baseline_snapshot);
        let final_entries = Self::p086_output_only_source_snapshot_signatures(final_snapshot);
        let mut changed = Vec::new();
        for (path, signature) in final_entries {
            if !Self::p086_is_source_path(&path) {
                continue;
            }
            if baseline.get(&path) != Some(&signature) {
                changed.push(path);
            }
        }
        for path in Self::p086_output_only_changed_source_files(final_changed_files) {
            if !baseline.contains_key(&path) {
                changed.push(path);
            }
        }
        changed.sort();
        changed.dedup();
        changed
    }

    fn p086_normalize_changed_path(path: &str) -> String {
        let trimmed = path.trim().trim_matches('"');
        trimmed
            .rsplit_once(" -> ")
            .map(|(_, new_path)| new_path.trim().trim_matches('"').to_string())
            .unwrap_or_else(|| trimmed.to_string())
    }

    fn p086_is_source_path(path: &str) -> bool {
        if path.starts_with("docs/evidence/")
            || path.starts_with("docs/proposals/")
            || path.starts_with(".chainworks/")
        {
            return false;
        }
        let source_root = path.starts_with("control-plane/")
            || path.starts_with("Chainworks Forge/")
            || path.starts_with("Chainworks ForgeTests/")
            || path.starts_with("examples/")
            || path.starts_with("scripts/");
        if !source_root {
            return false;
        }
        Path::new(path)
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| {
                matches!(
                    ext,
                    "rs" | "swift" | "sh" | "py" | "yaml" | "yml" | "toml" | "sql"
                )
            })
    }

    fn p086_worktree_has_post_continuation_change(
        readback: &serde_json::Value,
        worktree_root: Option<&str>,
        continuation_created_at: &str,
    ) -> bool {
        let Some(root) = worktree_root else {
            return false;
        };
        let Ok(created_at) = chrono::DateTime::parse_from_rfc3339(continuation_created_at) else {
            return false;
        };
        let created_epoch = created_at.timestamp();
        readback["changed_files"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|item| item.as_str())
            .any(|relative_path| {
                let path = Path::new(root).join(relative_path);
                let Ok(metadata) = std::fs::metadata(path) else {
                    return false;
                };
                let Ok(modified) = metadata.modified() else {
                    return false;
                };
                let Ok(duration) = modified.duration_since(UNIX_EPOCH) else {
                    return false;
                };
                duration.as_secs() as i64 >= created_epoch
            })
    }

    async fn p086_reconciliation_transcript_evidence(
        &self,
        continuation: &domain::continuation::ContinuationRecord,
    ) -> anyhow::Result<(String, Option<String>, Option<u64>)> {
        let Some(response_artifact_id) = continuation.response_artifact_id.as_deref() else {
            return Ok((
                "explicit_absence".to_string(),
                Some("no_response_artifact_before_reconciliation".to_string()),
                None,
            ));
        };
        let artifact_id = match response_artifact_id.parse::<domain::ids::ArtifactId>() {
            Ok(id) => id,
            Err(_) => {
                return Ok((
                    "explicit_absence".to_string(),
                    Some("invalid_response_artifact_id".to_string()),
                    None,
                ));
            }
        };
        let Some(artifact) = db::repos::artifacts::find_by_id(&self.pool, artifact_id).await?
        else {
            return Ok((
                "explicit_absence".to_string(),
                Some("response_artifact_row_missing".to_string()),
                None,
            ));
        };
        let bytes = match tokio::fs::read(&artifact.file_path).await {
            Ok(bytes) => bytes,
            Err(_) => {
                return Ok((
                    "explicit_absence".to_string(),
                    Some("response_artifact_unreadable".to_string()),
                    None,
                ));
            }
        };
        let value: serde_json::Value = match serde_json::from_slice(&bytes) {
            Ok(value) => value,
            Err(_) => {
                return Ok((
                    "explicit_absence".to_string(),
                    Some("response_artifact_invalid_json".to_string()),
                    None,
                ));
            }
        };
        let transcript_bytes = value["payload"]["transcript_bytes"].as_u64();
        if transcript_bytes.unwrap_or(0) > 0 {
            Ok(("captured".to_string(), None, transcript_bytes))
        } else {
            Ok((
                "explicit_absence".to_string(),
                Some("response_artifact_declares_empty_transcript".to_string()),
                transcript_bytes,
            ))
        }
    }

    fn p086_extract_test_gate_lines(transcript_text: &str) -> Vec<serde_json::Value> {
        transcript_text
            .lines()
            .filter(|line| {
                let lower = line.to_ascii_lowercase();
                lower.contains("test-gate")
                    || lower.contains("cargo test")
                    || lower.contains("xcodebuild")
                    || lower.contains("passed")
                    || lower.contains("failed")
            })
            .take(20)
            .map(|line| {
                let detail: String = line.chars().take(500).collect();
                let lower = detail.to_ascii_lowercase();
                let status = if lower.contains("failed") || lower.contains("failure") {
                    "failed"
                } else if lower.contains("passed") || lower.contains("ok") {
                    "passed"
                } else {
                    "observed"
                };
                let name = if lower.contains("test-gate") {
                    "test-gate"
                } else if lower.contains("cargo test") {
                    "cargo test"
                } else if lower.contains("xcodebuild") {
                    "xcodebuild"
                } else {
                    "provider transcript"
                };
                serde_json::json!({
                    "name": name,
                    "status": status,
                    "detail": detail
                })
            })
            .collect()
    }

    fn p086_tests_passed_count(tests_or_gates: &[serde_json::Value]) -> i64 {
        tests_or_gates
            .iter()
            .filter(|row| row.get("status").and_then(serde_json::Value::as_str) == Some("passed"))
            .count() as i64
    }

    fn p086_followup_validation_outcome(
        terminal_status: &str,
        tests_or_gates: &[serde_json::Value],
    ) -> Option<&'static str> {
        if tests_or_gates.is_empty() {
            return None;
        }
        if tests_or_gates
            .iter()
            .any(|row| row.get("status").and_then(serde_json::Value::as_str) == Some("failed"))
        {
            return Some("failed");
        }
        (terminal_status == "succeeded").then_some("success")
    }

    fn p086_fresh_retry_estimate_seconds(
        request_context: &serde_json::Value,
    ) -> (i64, &'static str) {
        if let Some(value) = request_context
            .get("fresh_retry_estimate_seconds")
            .and_then(serde_json::Value::as_i64)
            .filter(|value| *value > 0)
        {
            return (value, "fresh_retry_estimate_seconds");
        }
        if let Some(value) = request_context
            .get("max_wall_clock_seconds")
            .and_then(serde_json::Value::as_i64)
            .filter(|value| *value > 0)
        {
            return (value, "max_wall_clock_seconds");
        }
        (900, "default")
    }

    fn p086_continuation_duration_seconds(started_at: &str, completed_at: &str) -> Option<i64> {
        let started = chrono::DateTime::parse_from_rfc3339(started_at)
            .ok()?
            .with_timezone(&chrono::Utc);
        let completed = chrono::DateTime::parse_from_rfc3339(completed_at)
            .ok()?
            .with_timezone(&chrono::Utc);
        Some((completed - started).num_seconds().max(0))
    }

    async fn repair_p086_terminal_continuation_artifacts(
        &self,
        continuation: &domain::continuation::ContinuationRecord,
    ) -> anyhow::Result<()> {
        let ctx = db::repos::agent_work_continuations::find_continuation_execution_context(
            &self.pool,
            continuation,
        )
        .await?;
        let run_id = continuation.run_id.parse::<RunId>().with_context(|| {
            format!(
                "parse P086 terminal continuation run_id {}",
                continuation.run_id
            )
        })?;
        let run = runs::find_by_id(&self.pool, run_id).await?.ok_or_else(|| {
            anyhow::anyhow!(
                "P086 terminal continuation run not found: {}",
                continuation.run_id
            )
        })?;
        let stage_id = ctx
            .stage_id
            .unwrap_or_else(|| continuation.stage_execution_id.clone());
        let provider = ctx
            .runtime_provider
            .unwrap_or_else(|| "unknown".to_string());
        let model = ctx.runtime_model;
        let failure_reason = continuation
            .failure_reason
            .as_deref()
            .or(Some("terminal_artifact_repair"));

        self.settle_p086_continuation_with_materialized_artifacts(
            &run,
            &stage_id,
            &provider,
            model,
            continuation,
            &continuation.status,
            failure_reason,
            None,
            ctx.worktree_root
                .as_deref()
                .or(ctx.workspace_root.as_deref()),
            None,
        )
        .await
    }

    async fn reconcile_p086_continuation_from_evidence(
        &self,
        continuation: &domain::continuation::ContinuationRecord,
        failure_reason: &str,
    ) -> anyhow::Result<()> {
        let ctx = db::repos::agent_work_continuations::find_continuation_execution_context(
            &self.pool,
            continuation,
        )
        .await?;
        let run_id = continuation.run_id.parse::<RunId>().with_context(|| {
            format!(
                "parse P086 reconciliation continuation run_id {}",
                continuation.run_id
            )
        })?;
        let run = runs::find_by_id(&self.pool, run_id).await?.ok_or_else(|| {
            anyhow::anyhow!("P086 reconciliation run not found: {}", continuation.run_id)
        })?;
        let stage_id = ctx
            .stage_id
            .clone()
            .unwrap_or_else(|| continuation.stage_execution_id.clone());
        let provider = ctx
            .runtime_provider
            .clone()
            .unwrap_or_else(|| "unknown".to_string());
        let model = ctx.runtime_model.clone();
        let worktree_root_owned = ctx.worktree_root.clone().or(ctx.workspace_root.clone());
        let worktree_root = worktree_root_owned.as_deref();
        let readback = Self::p086_worktree_readback(worktree_root);
        let post_continuation_change = Self::p086_worktree_has_post_continuation_change(
            &readback,
            worktree_root,
            &continuation.created_at,
        );
        let provider_send_recorded =
            db::repos::agent_work_continuations::has_side_effect_ledger_row(
                &self.pool,
                &continuation.id,
                "provider_send",
            )
            .await?;
        let (transcript_evidence_status, transcript_absence_reason, transcript_bytes) = self
            .p086_reconciliation_transcript_evidence(continuation)
            .await?;
        db::repos::agent_work_continuations::record_p086_continuation_metric_event(
            &self.pool,
            Some(&continuation.run_id),
            Some(&continuation.stage_execution_id),
            Some(&continuation.agent_execution_id),
            Some(&continuation.id),
            "continuation_reconciliation_transcript_evidence_total",
            serde_json::json!({
                "evidence_source": transcript_evidence_status.clone(),
                "outcome": transcript_absence_reason.as_deref().unwrap_or("captured")
            }),
            1,
        )
        .await?;
        let terminal_status = if post_continuation_change && provider_send_recorded {
            "succeeded"
        } else {
            "no_progress"
        };
        let terminal_reason = if post_continuation_change && provider_send_recorded {
            if transcript_absence_reason.is_some() {
                Some("reconciled_from_post_continuation_worktree_evidence_with_explicit_transcript_absence")
            } else {
                Some("reconciled_from_post_continuation_worktree_and_transcript_evidence")
            }
        } else if post_continuation_change {
            Some("post_continuation_change_without_provider_send_evidence")
        } else {
            Some(failure_reason)
        };
        debug!(
            continuation_id = %continuation.id,
            transcript_evidence_status = %transcript_evidence_status,
            transcript_absence_reason = ?transcript_absence_reason,
            transcript_bytes = ?transcript_bytes,
            "P086 reconciliation read transcript evidence before terminal settlement"
        );
        self.settle_p086_continuation_with_materialized_artifacts(
            &run,
            &stage_id,
            &provider,
            model,
            continuation,
            terminal_status,
            terminal_reason,
            None,
            worktree_root,
            None,
        )
        .await
    }

    async fn run_continuation_worker(&self, continuation_id: &str) -> anyhow::Result<()> {
        use db::repos::agent_work_continuations::{
            claim_for_continuation_worker, find_by_id, find_continuation_execution_context,
            insert_side_effect_ledger_row, update_continuation_session, update_continuation_status,
            update_resurrection_phase, ContinuationClaimOutcome,
        };

        // 1. Load the continuation row.
        let Some(cont) = find_by_id(&self.pool, continuation_id).await? else {
            warn!(
                continuation_id,
                "ProcessContinuation: row not found; may have been swept"
            );
            return Ok(());
        };

        // 2. Skip rows already at terminal status or prompt-sent-or-later
        // replay rows.  A duplicate ProcessContinuation work item must never
        // rewind a row to queued or send a second provider prompt.
        if matches!(
            cont.status.as_str(),
            "succeeded" | "no_progress" | "failed" | "cancelled"
        ) {
            info!(
                continuation_id,
                status = cont.status,
                "ProcessContinuation: row already terminal; skipping"
            );
            return Ok(());
        }

        if matches!(
            cont.status.as_str(),
            "prompt_sent"
                | "observing"
                | "worktree_observed"
                | "needs_continuation_reconciliation"
                | "finalizing"
        ) {
            warn!(
                continuation_id,
                status = cont.status,
                "ProcessContinuation: prompt already sent; refusing duplicate provider send"
            );
            update_continuation_status(
                &self.pool,
                continuation_id,
                "needs_continuation_reconciliation",
                Some("duplicate_prompt_prevented"),
            )
            .await?;
            self.reconcile_p086_continuation_from_evidence(&cont, "duplicate_prompt_prevented")
                .await?;
            return Ok(());
        }

        // 3. Load execution context: session ids, provider name, workspace paths.
        let ctx = find_continuation_execution_context(&self.pool, &cont).await?;
        let run_id = cont
            .run_id
            .parse::<RunId>()
            .with_context(|| format!("parse P086 continuation run_id {}", cont.run_id))?;
        let run = runs::find_by_id(&self.pool, run_id)
            .await?
            .ok_or_else(|| anyhow::anyhow!("P086 continuation run not found: {}", cont.run_id))?;
        let stage_id = ctx
            .stage_id
            .clone()
            .unwrap_or_else(|| cont.stage_execution_id.clone());
        let provider = ctx
            .runtime_provider
            .clone()
            .unwrap_or_else(|| "unknown".to_string());
        let model = ctx.runtime_model.clone();
        let workspace_root = ctx
            .workspace_root
            .clone()
            .unwrap_or_else(|| ".".to_string());
        let worktree_root = ctx.worktree_root.clone();
        let daemon_generation_id = format!("daemon-{}", std::process::id());
        let worker_pid = std::process::id() as i64;
        info!(
            run_id = %cont.run_id,
            stage_execution_id = %cont.stage_execution_id,
            agent_execution_id = %cont.agent_execution_id,
            continuation_id = %cont.id,
            continuation_mode = %cont.mode,
            trigger_kind = %cont.trigger_kind,
            idempotency_scope = %cont.idempotency_scope,
            idempotency_key = %cont.idempotency_key,
            request_fingerprint_sha256 = %cont.request_fingerprint_sha256,
            command_journal_id = "unknown",
            provider_family = %provider,
            runtime_profile_id = %provider,
            daemon_generation_id = %daemon_generation_id,
            session_generation_id = ?ctx.session_generation_id,
            worker_pid = worker_pid,
            lifecycle_status = %cont.status,
            failure_reason = ?cont.failure_reason,
            reconciliation_status = ?cont.reconciliation_status,
            "P086 continuation worker correlation event"
        );

        if cont.status == "cancelling" {
            let provider_send_recorded =
                db::repos::agent_work_continuations::has_side_effect_ledger_row(
                    &self.pool,
                    continuation_id,
                    "provider_send",
                )
                .await?;
            if provider_send_recorded {
                insert_side_effect_ledger_row(
                    &self.pool,
                    continuation_id,
                    &cont.idempotency_key,
                    "provider_cancel",
                    4,
                    "failed",
                    Some(&cont.request_fingerprint_sha256),
                    None,
                )
                .await?;
                update_continuation_status(
                    &self.pool,
                    continuation_id,
                    "needs_continuation_reconciliation",
                    Some("cancel_termination_unverified"),
                )
                .await?;
                self.reconcile_p086_continuation_from_evidence(
                    &cont,
                    "cancel_termination_unverified",
                )
                .await?;
            } else {
                self.settle_p086_continuation_with_materialized_artifacts(
                    &run,
                    &stage_id,
                    &provider,
                    model,
                    &cont,
                    "cancelled",
                    Some("cancelled_before_provider_send"),
                    None,
                    worktree_root.as_deref().or(Some(workspace_root.as_str())),
                    None,
                )
                .await?;
            }
            return Ok(());
        }

        let input_manifest = match input_manifest_for_continuation(
            &self.pool,
            run_id,
            &cont.stage_execution_id,
            &cont.agent_execution_id,
        )
        .await
        {
            Ok(manifest) => manifest,
            Err(error) => {
                let reason = format!(
                    "input_context_preflight_failed: {}",
                    redact_runtime_message(&error.to_string()),
                );
                self.settle_p086_continuation_with_materialized_artifacts(
                    &run,
                    &stage_id,
                    &provider,
                    model,
                    &cont,
                    "failed",
                    Some(&reason),
                    None,
                    worktree_root.as_deref().or(Some(workspace_root.as_str())),
                    None,
                )
                .await?;
                return Ok(());
            }
        };

        // 4. Live-handle continuation needs the original runtime generation id.
        // Provider-session resurrection owns a new attach process, then proves
        // the requested provider session id before sending any prompt. P086 also
        // permits output-only recovery over resurrection when the live ACP handle
        // is already gone; output-only semantics are retained for settlement.
        let output_only_recovery = cont.mode == "output_only_recovery";
        let output_only_resurrection = if output_only_recovery {
            match ctx.session_generation_id.as_deref() {
                Some(generation_id) => {
                    !self
                        .acp
                        .has_live_session(generation_id, ctx.provider_session_id.as_deref())
                        .await
                        && ctx.provider_session_id.is_some()
                }
                None => ctx.provider_session_id.is_some(),
            }
        } else {
            false
        };
        let is_provider_session_resurrection =
            cont.mode == "provider_session_resurrection" || output_only_resurrection;
        let session_generation_id = if is_provider_session_resurrection {
            format!("p086-resurrection-{}", cont.id)
        } else {
            let Some(session_generation_id) = ctx.session_generation_id.clone() else {
                info!(
                    continuation_id,
                    "ProcessContinuation: no session_generation_id; settling no_progress"
                );
                self.settle_p086_continuation_with_materialized_artifacts(
                    &run,
                    &stage_id,
                    &provider,
                    model,
                    &cont,
                    "no_progress",
                    Some("no_session_generation_id"),
                    None,
                    worktree_root.as_deref().or(Some(workspace_root.as_str())),
                    None,
                )
                .await?;
                return Ok(());
            };
            session_generation_id
        };

        // 5. Atomically claim the row and register supervised-worker
        // ownership.  This is the CAS boundary before live session checks and
        // side-effect ledger writes.
        match claim_for_continuation_worker(
            &self.pool,
            continuation_id,
            worker_pid,
            &daemon_generation_id,
            &session_generation_id,
        )
        .await?
        {
            ContinuationClaimOutcome::Claimed(_) => {}
            ContinuationClaimOutcome::Missing => {
                warn!(
                    continuation_id,
                    "ProcessContinuation: row disappeared before claim"
                );
                return Ok(());
            }
            ContinuationClaimOutcome::Terminal(row) => {
                info!(
                    continuation_id,
                    status = row.status,
                    "ProcessContinuation: row terminal before claim; skipping"
                );
                return Ok(());
            }
            ContinuationClaimOutcome::PromptAlreadySent(row) => {
                warn!(
                    continuation_id,
                    status = row.status,
                    "ProcessContinuation: prompt already sent before claim; refusing duplicate provider send"
                );
                update_continuation_status(
                    &self.pool,
                    continuation_id,
                    "needs_continuation_reconciliation",
                    Some("duplicate_prompt_prevented"),
                )
                .await?;
                self.reconcile_p086_continuation_from_evidence(
                    row.as_ref(),
                    "duplicate_prompt_prevented",
                )
                .await?;
                return Ok(());
            }
            ContinuationClaimOutcome::AlreadyActive(row) => {
                info!(
                    continuation_id,
                    status = row.status,
                    "ProcessContinuation: continuation already active; skipping duplicate work item"
                );
                return Ok(());
            }
        }

        // 6. Stamp session ids onto the continuation row for provenance / recovery.
        update_continuation_session(
            &self.pool,
            continuation_id,
            &session_generation_id,
            ctx.provider_session_id.as_deref(),
        )
        .await?;
        db::repos::agent_work_continuations::refresh_supervised_worker_heartbeat(
            &self.pool,
            continuation_id,
            worker_pid,
            &daemon_generation_id,
        )
        .await?;

        enum RequestMode {
            ResurrectionAttach,
            ResurrectedPrompt,
            LivePrompt,
        }

        let build_request =
            |mode: RequestMode, prompt: String, provider_session_id: Option<String>| {
                let (stage_prefix, keep_session_alive, reuse_existing_session) = match mode {
                    RequestMode::ResurrectionAttach => ("resurrection_attach", true, false),
                    RequestMode::ResurrectedPrompt => ("continuation", false, true),
                    RequestMode::LivePrompt => ("continuation", true, true),
                };
                acp::ExecutionRequest {
                    agent_execution_id: None,
                    run_id,
                    stage_execution_id: Some(cont.stage_execution_id.clone()),
                    stage_id: format!(
                        "{stage_prefix}_{}",
                        &continuation_id[..8.min(continuation_id.len())]
                    ),
                    attempt_number: 1,
                    agent_id: "code_writer".to_string(),
                    provider: provider.clone(),
                    model: model.clone(),
                    effort: None,
                    workspace_root: workspace_root.clone(),
                    prompt,
                    worktree_root: worktree_root.clone(),
                    worktree_write_enabled: worktree_root.is_some(),
                    worktree_strategy: None,
                    expected_output_paths: Vec::new(),
                    expected_outputs: Vec::new(),
                    keep_session_alive,
                    reuse_existing_session,
                    session_generation_id: Some(session_generation_id.clone()),
                    provider_session_id,
                    provider_runtime_home: None,
                    mcp_servers: Vec::new(),
                    chainworks_meta_root: ctx.chainworks_meta_root.clone(),
                    legacy_broad_discovery_policy:
                        domain::discovery::LegacyBroadDiscoveryPolicy::Disabled,
                    xcode_shim_injection_signal: false,
                    requires_xcode_host_execution: false,
                    owner_kind: "stage_execution".to_string(),
                    owner_id: Some(cont.stage_execution_id.clone()),
                    origin_stage_id: None,
                    origin_stage_execution_id: None,
                    mediation_record_id: None,
                    toolchain_home: None,
                    toolchain_go_scope_enabled: false,
                    approved_metadata_root: None,
                    p079_repair_canonical_paths: None,
                    input_manifest: input_manifest.clone(),
                }
            };

        if is_provider_session_resurrection {
            let Some(provider_session_id) = ctx
                .provider_session_id
                .clone()
                .filter(|value| !value.trim().is_empty())
            else {
                update_resurrection_phase(
                    &self.pool,
                    continuation_id,
                    ResurrectionPhase::FailedClosed,
                    Some("attach_timeout"),
                )
                .await?;
                self.settle_p086_continuation_with_materialized_artifacts(
                    &run,
                    &stage_id,
                    &provider,
                    model,
                    &cont,
                    "failed",
                    Some("provider_session_id_required"),
                    None,
                    worktree_root.as_deref().or(Some(workspace_root.as_str())),
                    None,
                )
                .await?;
                return Ok(());
            };

            update_resurrection_phase(
                &self.pool,
                continuation_id,
                ResurrectionPhase::Launching,
                None,
            )
            .await?;
            let canonical_worktree_root =
                worktree_root.as_deref().unwrap_or(workspace_root.as_str());
            let output_only_source_baseline = if output_only_recovery {
                Some(Self::p086_output_only_source_snapshot(Some(
                    canonical_worktree_root,
                )))
            } else {
                None
            };
            let attach_started_at = chrono::Utc::now().to_rfc3339();
            let launch_observer = Arc::new(P086ResurrectionLaunchObserver {
                pool: self.pool.clone(),
                continuation_id: continuation_id.to_string(),
                worker_pid,
                daemon_generation_id: daemon_generation_id.clone(),
            });
            let continuation_prompt = Self::p086_continuation_prompt(
                &cont,
                &session_generation_id,
                Some(&provider_session_id),
                canonical_worktree_root,
            );
            let mut attach_request = build_request(
                RequestMode::ResurrectionAttach,
                continuation_prompt.clone(),
                Some(provider_session_id.clone()),
            );
            let attach_result = match acp::input_context::bind_request_manifest(&mut attach_request)
            {
                Ok(()) => {
                    self.acp
                        .attach_provider_session_for_resurrection_with_launch_observer(
                            attach_request,
                            Some(launch_observer),
                        )
                        .await
                }
                Err(error) => Err(error),
            };

            let attach_result = match attach_result {
                Ok(result) => result,
                Err(err) => {
                    let err_text = err.to_string();
                    let failure_class = if acp::input_context::is_input_context_error(&err) {
                        "input_context_preflight_failed"
                    } else if err_text.contains("identity_mismatch") {
                        "actual_session_mismatch"
                    } else if err_text.contains("unsupported") {
                        "unsupported"
                    } else if err_text.contains("provider_session_id_required") {
                        "expired_or_missing_session"
                    } else if err_text.contains("auth") {
                        "auth_failure"
                    } else {
                        "provider_rejected"
                    };
                    update_resurrection_phase(
                        &self.pool,
                        continuation_id,
                        ResurrectionPhase::FailedClosed,
                        Some("attach_timeout"),
                    )
                    .await?;
                    db::repos::agent_work_continuations::record_p086_continuation_metric_event(
                        &self.pool,
                        Some(&cont.run_id),
                        Some(&cont.stage_execution_id),
                        Some(&cont.agent_execution_id),
                        Some(&cont.id),
                        "provider_session_resurrection_attach_failure_total",
                        serde_json::json!({
                            "mode": cont.mode,
                            "failure_class": failure_class,
                            "outcome": "failed_closed"
                        }),
                        1,
                    )
                    .await?;
                    self.settle_p086_continuation_with_materialized_artifacts(
                        &run,
                        &stage_id,
                        &provider,
                        model,
                        &cont,
                        "failed",
                        Some(failure_class),
                        None,
                        worktree_root.as_deref().or(Some(workspace_root.as_str())),
                        None,
                    )
                    .await?;
                    return Ok(());
                }
            };
            update_resurrection_phase(
                &self.pool,
                continuation_id,
                ResurrectionPhase::AttachedUnprompted,
                None,
            )
            .await?;
            db::repos::agent_work_continuations::record_p086_continuation_metric_event(
                &self.pool,
                Some(&cont.run_id),
                Some(&cont.stage_execution_id),
                Some(&cont.agent_execution_id),
                Some(&cont.id),
                "provider_session_resurrection_attach_success_total",
                serde_json::json!({
                    "mode": cont.mode,
                    "outcome": "attached"
                }),
                1,
            )
            .await?;

            if let (Some(child_pid), Some(process_group_id)) = (
                attach_result.managed_child_pid,
                attach_result.managed_process_group_id,
            ) {
                let process_uid = unsafe { libc::getuid() } as i64;
                db::repos::agent_work_continuations::set_supervised_worker_provider_process(
                    &self.pool,
                    continuation_id,
                    worker_pid,
                    &daemon_generation_id,
                    child_pid as i64,
                    process_group_id as i64,
                    process_uid,
                )
                .await?;
            }

            insert_side_effect_ledger_row(
                &self.pool,
                continuation_id,
                &cont.idempotency_key,
                "provider_session_attach",
                0,
                "committed",
                Some(&cont.request_fingerprint_sha256),
                None,
            )
            .await?;

            let attach_completed_at = chrono::Utc::now().to_rfc3339();
            let prompt_turn_marker_id =
                format!("p086-prompt-turn:{continuation_id}:provider_session_attach");
            let target_agent_execution_id = cont.agent_execution_id.clone();
            let target_stage_execution_id = cont.stage_execution_id.clone();
            let request_fingerprint_sha256 = cont.request_fingerprint_sha256.clone();
            let mut raw_receipt = serde_json::Map::new();
            raw_receipt.insert("schema_version".into(), serde_json::Value::from(2));
            raw_receipt.insert(
                "continuation_id".into(),
                serde_json::Value::String(cont.id.clone()),
            );
            raw_receipt.insert(
                "agent_execution_id".into(),
                serde_json::Value::String(cont.agent_execution_id.clone()),
            );
            raw_receipt.insert(
                "run_id".into(),
                serde_json::Value::String(cont.run_id.clone()),
            );
            raw_receipt.insert(
                "requested_provider_session_id".into(),
                serde_json::Value::String(attach_result.requested_provider_session_id.clone()),
            );
            raw_receipt.insert(
                "actual_provider_session_id".into(),
                serde_json::Value::String(attach_result.actual_provider_session_id.clone()),
            );
            raw_receipt.insert(
                "identity_proof_source".into(),
                serde_json::Value::String(attach_result.identity_proof_source.clone()),
            );
            raw_receipt.insert(
                "identity_proof_observed_at".into(),
                serde_json::Value::String(attach_result.identity_proof_observed_at.clone()),
            );
            raw_receipt.insert("identity_proof_artifact_id".into(), serde_json::Value::Null);
            raw_receipt.insert(
                "adapter_id".into(),
                serde_json::Value::String(attach_result.adapter_id.clone()),
            );
            raw_receipt.insert(
                "adapter_capability_version".into(),
                serde_json::Value::String(attach_result.adapter_capability_version.clone()),
            );
            raw_receipt.insert(
                "attach_request_id".into(),
                serde_json::Value::String(cont.idempotency_key.clone()),
            );
            raw_receipt.insert(
                "managed_child_pid".into(),
                serde_json::to_value(attach_result.managed_child_pid)?,
            );
            raw_receipt.insert(
                "managed_process_group_id".into(),
                serde_json::to_value(attach_result.managed_process_group_id)?,
            );
            raw_receipt.insert(
                "managed_child_start_time".into(),
                serde_json::Value::String(attach_completed_at.clone()),
            );
            raw_receipt.insert(
                "adapter_runtime_home_realpath".into(),
                serde_json::Value::Null,
            );
            raw_receipt.insert(
                "adapter_runtime_home_dev_ino".into(),
                serde_json::Value::Null,
            );
            raw_receipt.insert(
                "process_started_at".into(),
                serde_json::Value::String(attach_started_at.clone()),
            );
            raw_receipt.insert(
                "attach_started_at".into(),
                serde_json::Value::String(attach_started_at.clone()),
            );
            raw_receipt.insert(
                "attach_completed_at".into(),
                serde_json::Value::String(attach_completed_at.clone()),
            );
            raw_receipt.insert("prompt_sent_at".into(), serde_json::Value::Null);
            raw_receipt.insert(
                "resurrection_phase".into(),
                serde_json::Value::String("attached_unprompted".into()),
            );
            raw_receipt.insert(
                "orphan_reap_required".into(),
                serde_json::Value::Bool(false),
            );
            raw_receipt.insert("orphan_reap_verified".into(), serde_json::Value::Bool(true));
            raw_receipt.insert(
                "output_only".into(),
                serde_json::Value::Bool(output_only_recovery),
            );
            raw_receipt.insert(
                "source_edit_allowance".into(),
                serde_json::Value::Bool(!output_only_recovery),
            );
            raw_receipt.insert(
                "changed_source_files_count".into(),
                serde_json::Value::from(0),
            );
            raw_receipt.insert(
                "changed_source_files".into(),
                serde_json::Value::Array(Vec::new()),
            );
            raw_receipt.insert(
                "output_only_source_proof".into(),
                serde_json::json!({
                    "proof_source": if output_only_source_baseline.is_some() {
                        "source_snapshot_pre_post"
                    } else {
                        "git_status_short_final"
                    },
                    "baseline_source_entry_count": output_only_source_baseline
                        .as_ref()
                        .and_then(|baseline| baseline.get("entry_count"))
                        .and_then(serde_json::Value::as_u64)
                        .unwrap_or(0),
                    "baseline_source_sha256": output_only_source_baseline
                        .as_ref()
                        .and_then(|baseline| baseline.get("snapshot_sha256"))
                        .and_then(serde_json::Value::as_str),
                    "baseline_changed_files_count": 0,
                    "baseline_sha256": output_only_source_baseline
                        .as_ref()
                        .map(|baseline| sha256_digest(baseline.to_string().as_bytes()))
                }),
            );
            raw_receipt.insert("failure_class".into(), serde_json::Value::Null);
            raw_receipt.insert("resurrection_deadline_at".into(), serde_json::Value::Null);
            raw_receipt.insert(
                "resurrection_last_heartbeat_at".into(),
                serde_json::Value::String(attach_completed_at.clone()),
            );
            raw_receipt.insert("resurrection_timeout_class".into(), serde_json::Value::Null);
            raw_receipt.insert("timeout_settled_at".into(), serde_json::Value::Null);
            raw_receipt.insert(
                "target_agent_execution_id".into(),
                serde_json::Value::String(target_agent_execution_id),
            );
            raw_receipt.insert(
                "target_stage_execution_id".into(),
                serde_json::Value::String(target_stage_execution_id),
            );
            raw_receipt.insert(
                "request_fingerprint_sha256".into(),
                serde_json::Value::String(request_fingerprint_sha256),
            );
            raw_receipt.insert(
                "prompt_turn_marker_id".into(),
                serde_json::Value::String(prompt_turn_marker_id),
            );
            raw_receipt.insert("provider_request_id".into(), serde_json::Value::Null);
            raw_receipt.insert("provider_turn_id".into(), serde_json::Value::Null);
            raw_receipt.insert(
                "session_store_transcript_path".into(),
                serde_json::Value::Null,
            );
            raw_receipt.insert(
                "session_store_transcript_digest".into(),
                serde_json::Value::Null,
            );
            raw_receipt.insert(
                "session_store_recovery_result".into(),
                serde_json::Value::String("not_attempted".into()),
            );
            raw_receipt.insert("session_store_read_at".into(), serde_json::Value::Null);
            raw_receipt.insert(
                "session_store_ownership_source".into(),
                serde_json::Value::Null,
            );
            raw_receipt.insert(
                "session_store_latest_turn_id".into(),
                serde_json::Value::Null,
            );
            raw_receipt.insert(
                "session_store_latest_tool_activity_at".into(),
                serde_json::Value::Null,
            );
            let raw_receipt_json = serde_json::Value::Object(raw_receipt);
            let mut current_receipt_json = raw_receipt_json.clone();
            if let Err(error) = db::repos::p086_resurrection_raw_receipts::upsert(
                &self.pool,
                continuation_id,
                &serde_json::to_string(&raw_receipt_json)?,
                &attach_completed_at,
            )
            .await
            {
                warn!(
                    continuation_id,
                    error = %error,
                    "P086 provider-session resurrection raw attach receipt persistence failed; closing attached session"
                );
                self.fail_close_p086_resurrection_attach_receipt_persistence(
                    &run,
                    &stage_id,
                    &provider,
                    model.clone(),
                    &cont,
                    &session_generation_id,
                    worktree_root.as_deref().or(Some(workspace_root.as_str())),
                )
                .await?;
                return Ok(());
            }

            let redacted_receipt_json =
                Self::p086_redacted_resurrection_attach_receipt(&current_receipt_json);
            let (attach_receipt_artifact_id, attach_receipt_sha256) = match self
                .persist_p086_continuation_json_artifact(
                    &run,
                    &stage_id,
                    "code_writer",
                    &provider,
                    model.clone(),
                    &cont.agent_execution_id,
                    &cont.id,
                    "provider_session_attach_receipt",
                    "provider_session_attach_receipt_v2",
                    &redacted_receipt_json,
                )
                .await
            {
                Ok(value) => value,
                Err(error) => {
                    warn!(
                        continuation_id,
                        error = %error,
                        "P086 provider-session resurrection redacted attach receipt persistence failed; closing attached session"
                    );
                    self.fail_close_p086_resurrection_attach_receipt_persistence(
                        &run,
                        &stage_id,
                        &provider,
                        model.clone(),
                        &cont,
                        &session_generation_id,
                        worktree_root.as_deref().or(Some(workspace_root.as_str())),
                    )
                    .await?;
                    return Ok(());
                }
            };
            db::repos::agent_work_continuations::set_evidence_artifact_ids(
                &self.pool,
                continuation_id,
                Some(&attach_receipt_artifact_id),
                None,
                None,
                None,
            )
            .await?;
            info!(
                continuation_id,
                attach_receipt_artifact_id,
                attach_receipt_sha256,
                "P086 provider-session resurrection attach receipt persisted"
            );

            let has_pending = db::repos::agent_work_continuations::has_pending_approval_for_run(
                &self.pool,
                &cont.run_id,
            )
            .await?;
            if has_pending {
                let _ = self.acp.close_session(&session_generation_id).await;
                update_resurrection_phase(
                    &self.pool,
                    continuation_id,
                    ResurrectionPhase::FailedClosed,
                    Some("unprompted_timeout"),
                )
                .await?;
                self.settle_p086_continuation_with_materialized_artifacts(
                    &run,
                    &stage_id,
                    &provider,
                    model,
                    &cont,
                    "failed",
                    Some("approval_required"),
                    None,
                    worktree_root.as_deref().or(Some(workspace_root.as_str())),
                    None,
                )
                .await?;
                return Ok(());
            }

            insert_side_effect_ledger_row(
                &self.pool,
                continuation_id,
                &cont.idempotency_key,
                "runtime_lease",
                1,
                "committed",
                Some(&cont.request_fingerprint_sha256),
                None,
            )
            .await?;
            insert_side_effect_ledger_row(
                &self.pool,
                continuation_id,
                &cont.idempotency_key,
                "worktree_lease",
                2,
                "committed",
                Some(&cont.request_fingerprint_sha256),
                None,
            )
            .await?;
            update_continuation_status(&self.pool, continuation_id, "running", None).await?;
            db::repos::agent_work_continuations::refresh_supervised_worker_heartbeat(
                &self.pool,
                continuation_id,
                worker_pid,
                &daemon_generation_id,
            )
            .await?;

            let inserted = insert_side_effect_ledger_row(
                &self.pool,
                continuation_id,
                &cont.idempotency_key,
                "provider_send",
                3,
                "committed",
                Some(&cont.request_fingerprint_sha256),
                None,
            )
            .await?;
            if inserted == 0 {
                let _ = self.acp.close_session(&session_generation_id).await;
                update_resurrection_phase(
                    &self.pool,
                    continuation_id,
                    ResurrectionPhase::FailedClosed,
                    Some("prompt_timeout"),
                )
                .await?;
                update_continuation_status(
                    &self.pool,
                    continuation_id,
                    "needs_continuation_reconciliation",
                    Some("duplicate_prompt_prevented"),
                )
                .await?;
                return Ok(());
            }

            self.persist_p086_canonical_request_artifact(
                &run,
                &stage_id,
                &provider,
                model.clone(),
                &cont,
                &session_generation_id,
                canonical_worktree_root,
            )
            .await?;
            let prompt_sent_at = chrono::Utc::now().to_rfc3339();
            update_resurrection_phase(
                &self.pool,
                continuation_id,
                ResurrectionPhase::Prompting,
                None,
            )
            .await?;
            update_continuation_status(&self.pool, continuation_id, "prompt_sent", None).await?;
            current_receipt_json["prompt_sent_at"] =
                serde_json::Value::String(prompt_sent_at.clone());
            current_receipt_json["resurrection_phase"] =
                serde_json::Value::String("prompting".to_string());
            current_receipt_json["resurrection_last_heartbeat_at"] =
                serde_json::Value::String(prompt_sent_at.clone());
            self.refresh_p086_resurrection_attach_receipt(
                continuation_id,
                Some(&attach_receipt_artifact_id),
                &current_receipt_json,
                &prompt_sent_at,
            )
            .await?;
            db::repos::agent_work_continuations::record_p086_continuation_metric_event(
                &self.pool,
                Some(&cont.run_id),
                Some(&cont.stage_execution_id),
                Some(&cont.agent_execution_id),
                Some(&cont.id),
                "provider_session_resurrection_prompt_sent_total",
                serde_json::json!({
                    "mode": cont.mode,
                    "outcome": "prompt_sent"
                }),
                1,
            )
            .await?;
            db::repos::agent_work_continuations::refresh_supervised_worker_heartbeat(
                &self.pool,
                continuation_id,
                worker_pid,
                &daemon_generation_id,
            )
            .await?;

            let exec_result = self
                .acp
                .execute(build_request(
                    RequestMode::ResurrectedPrompt,
                    continuation_prompt,
                    Some(provider_session_id.clone()),
                ))
                .await;
            let _ = self.acp.close_session(&session_generation_id).await;
            let settling_at = chrono::Utc::now().to_rfc3339();
            update_resurrection_phase(
                &self.pool,
                continuation_id,
                ResurrectionPhase::Settling,
                None,
            )
            .await?;
            current_receipt_json["resurrection_phase"] =
                serde_json::Value::String("settling".to_string());
            current_receipt_json["resurrection_last_heartbeat_at"] =
                serde_json::Value::String(settling_at.clone());
            self.refresh_p086_resurrection_attach_receipt(
                continuation_id,
                Some(&attach_receipt_artifact_id),
                &current_receipt_json,
                &settling_at,
            )
            .await?;

            match exec_result {
                Ok(result) => {
                    if let Some(recovery) = result.provider_session_store_recovery.as_ref() {
                        current_receipt_json["session_store_recovery_result"] =
                            serde_json::Value::String(recovery.result.clone());
                        current_receipt_json["session_store_transcript_path"] = recovery
                            .transcript_path
                            .as_ref()
                            .map(|value| serde_json::Value::String(value.clone()))
                            .unwrap_or(serde_json::Value::Null);
                        current_receipt_json["session_store_transcript_digest"] = recovery
                            .transcript_digest
                            .as_ref()
                            .map(|value| serde_json::Value::String(value.clone()))
                            .unwrap_or(serde_json::Value::Null);
                        current_receipt_json["session_store_read_at"] = recovery
                            .read_at
                            .as_ref()
                            .map(|value| serde_json::Value::String(value.clone()))
                            .unwrap_or(serde_json::Value::Null);
                        current_receipt_json["session_store_ownership_source"] = recovery
                            .ownership_source
                            .as_ref()
                            .map(|value| serde_json::Value::String(value.clone()))
                            .unwrap_or(serde_json::Value::Null);
                        current_receipt_json["session_store_latest_turn_id"] = recovery
                            .latest_turn_id
                            .as_ref()
                            .map(|value| serde_json::Value::String(value.clone()))
                            .unwrap_or(serde_json::Value::Null);
                        current_receipt_json["session_store_latest_tool_activity_at"] = recovery
                            .latest_tool_activity_at
                            .as_ref()
                            .map(|value| serde_json::Value::String(value.clone()))
                            .unwrap_or(serde_json::Value::Null);
                        self.refresh_p086_resurrection_attach_receipt(
                            continuation_id,
                            Some(&attach_receipt_artifact_id),
                            &current_receipt_json,
                            &chrono::Utc::now().to_rfc3339(),
                        )
                        .await?;
                    }
                    if result.status == AgentStatus::Completed
                        && !Self::p086_result_contains_all_correlation_terms(
                            &result,
                            &[
                                &format!(
                                    "p086-prompt-turn:{continuation_id}:provider_session_attach"
                                ),
                                &cont.request_fingerprint_sha256,
                                &cont.stage_execution_id,
                                &cont.agent_execution_id,
                                &provider_session_id,
                            ],
                        )
                    {
                        warn!(
                            continuation_id,
                            stage_execution_id = %cont.stage_execution_id,
                            agent_execution_id = %cont.agent_execution_id,
                            "P086 provider-session resurrection terminal response missing prompt correlation proof"
                        );
                        self.settle_p086_continuation_with_materialized_artifacts(
                            &run,
                            &stage_id,
                            &provider,
                            model.clone(),
                            &cont,
                            "failed",
                            Some("terminal_response_uncorrelated"),
                            None,
                            worktree_root.as_deref().or(Some(workspace_root.as_str())),
                            output_only_source_baseline.as_ref(),
                        )
                        .await?;
                        update_resurrection_phase(
                            &self.pool,
                            continuation_id,
                            ResurrectionPhase::FailedClosed,
                            None,
                        )
                        .await?;
                        let failed_at = chrono::Utc::now().to_rfc3339();
                        current_receipt_json["resurrection_phase"] =
                            serde_json::Value::String("failed_closed".to_string());
                        current_receipt_json["failure_class"] =
                            serde_json::Value::String("provider_rejected".to_string());
                        current_receipt_json["resurrection_last_heartbeat_at"] =
                            serde_json::Value::String(failed_at.clone());
                        self.refresh_p086_resurrection_attach_receipt(
                            continuation_id,
                            Some(&attach_receipt_artifact_id),
                            &current_receipt_json,
                            &failed_at,
                        )
                        .await?;
                        return Ok(());
                    }
                    for next_status in ["observing", "worktree_observed", "finalizing"] {
                        db::repos::agent_work_continuations::update_continuation_status_unless_cancelling(
                            &self.pool,
                            continuation_id,
                            next_status,
                            None,
                        )
                        .await?;
                    }
                    let (final_status, failure_reason) = if result.status == AgentStatus::Completed
                    {
                        ("succeeded", None)
                    } else {
                        ("no_progress", Some("provider_incomplete"))
                    };
                    self.settle_p086_continuation_with_materialized_artifacts(
                        &run,
                        &stage_id,
                        &provider,
                        model.clone(),
                        &cont,
                        final_status,
                        failure_reason,
                        Some(&result),
                        worktree_root.as_deref().or(Some(workspace_root.as_str())),
                        output_only_source_baseline.as_ref(),
                    )
                    .await?;
                    let completed_at = chrono::Utc::now().to_rfc3339();
                    update_resurrection_phase(
                        &self.pool,
                        continuation_id,
                        ResurrectionPhase::Completed,
                        None,
                    )
                    .await?;
                    current_receipt_json["resurrection_phase"] =
                        serde_json::Value::String("completed".to_string());
                    current_receipt_json["resurrection_last_heartbeat_at"] =
                        serde_json::Value::String(completed_at.clone());
                    self.refresh_p086_resurrection_attach_receipt(
                        continuation_id,
                        Some(&attach_receipt_artifact_id),
                        &current_receipt_json,
                        &completed_at,
                    )
                    .await?;
                }
                Err(err) => {
                    warn!(
                        continuation_id,
                        provider = provider,
                        error = %err,
                        "P086 provider-session resurrection prompt failed"
                    );
                    let (failure_reason, failure_class) =
                        if acp::input_context::is_input_context_error(&err) {
                            (
                                "input_context_preflight_failed",
                                "input_context_preflight_failed",
                            )
                        } else {
                            ("provider_error", "provider_rejected")
                        };
                    self.settle_p086_continuation_with_materialized_artifacts(
                        &run,
                        &stage_id,
                        &provider,
                        model,
                        &cont,
                        "failed",
                        Some(failure_reason),
                        None,
                        worktree_root.as_deref().or(Some(workspace_root.as_str())),
                        output_only_source_baseline.as_ref(),
                    )
                    .await?;
                    update_resurrection_phase(
                        &self.pool,
                        continuation_id,
                        ResurrectionPhase::FailedClosed,
                        Some("settle_timeout"),
                    )
                    .await?;
                    let failed_at = chrono::Utc::now().to_rfc3339();
                    current_receipt_json["resurrection_phase"] =
                        serde_json::Value::String("failed_closed".to_string());
                    current_receipt_json["failure_class"] =
                        serde_json::Value::String(failure_class.to_string());
                    current_receipt_json["resurrection_last_heartbeat_at"] =
                        serde_json::Value::String(failed_at.clone());
                    self.refresh_p086_resurrection_attach_receipt(
                        continuation_id,
                        Some(&attach_receipt_artifact_id),
                        &current_receipt_json,
                        &failed_at,
                    )
                    .await?;
                }
            }
            return Ok(());
        }

        // 7. Check live session — live_handle_continuation requires the session handle to exist.
        let has_live = self
            .acp
            .has_live_session(&session_generation_id, ctx.provider_session_id.as_deref())
            .await;

        if !has_live {
            info!(
                continuation_id,
                session_generation_id,
                "ProcessContinuation: no live ACP session; settling no_progress"
            );
            self.settle_p086_continuation_with_materialized_artifacts(
                &run,
                &stage_id,
                &provider,
                model,
                &cont,
                "no_progress",
                Some("live_handle_not_found"),
                None,
                worktree_root.as_deref().or(Some(workspace_root.as_str())),
                None,
            )
            .await?;
            return Ok(());
        }
        if let Some(binding) = self
            .acp
            .live_session_process_binding(&session_generation_id)
            .await
        {
            let process_uid = unsafe { libc::getuid() } as i64;
            db::repos::agent_work_continuations::set_supervised_worker_provider_process(
                &self.pool,
                continuation_id,
                worker_pid,
                &daemon_generation_id,
                binding.child_pid as i64,
                binding.process_group_id as i64,
                process_uid,
            )
            .await?;
        } else {
            warn!(
                continuation_id,
                session_generation_id,
                "ProcessContinuation: live ACP session had no provider process binding"
            );
        }

        insert_side_effect_ledger_row(
            &self.pool,
            continuation_id,
            &cont.idempotency_key,
            "provider_session_attach",
            0,
            "committed",
            Some(&cont.request_fingerprint_sha256),
            None,
        )
        .await?;
        let attach_receipt_json = serde_json::json!({
            "schema_version": "provider_session_attach_receipt_v1",
            "artifact_kind": "provider_session_attach_receipt",
            "run_id": cont.run_id,
            "stage_execution_id": cont.stage_execution_id,
            "agent_execution_id": cont.agent_execution_id,
            "continuation_id": cont.id,
            "created_at": chrono::Utc::now().to_rfc3339(),
            "redaction_tier": "partial",
            "retention_policy": "retain_with_run",
            "payload": {
                "mode": cont.mode,
                "attach_kind": "live_handle_continuation",
                "session_generation_id": session_generation_id,
                "provider_session_id": ctx.provider_session_id.as_deref(),
                "runtime_profile_id": provider,
                "orphan_reap_required": false,
                "orphan_reap_verified": true,
                "managed_process_reused": true,
                "output_only": cont.mode == "output_only_recovery",
                "source_edit_allowance": cont.mode != "output_only_recovery",
                "changed_source_files_count": 0
            }
        });
        let (attach_receipt_artifact_id, attach_receipt_sha256) = self
            .persist_p086_continuation_json_artifact(
                &run,
                &stage_id,
                "code_writer",
                &provider,
                model.clone(),
                &cont.agent_execution_id,
                &cont.id,
                "provider_session_attach_receipt",
                "provider_session_attach_receipt_v1",
                &attach_receipt_json,
            )
            .await?;
        db::repos::agent_work_continuations::set_evidence_artifact_ids(
            &self.pool,
            continuation_id,
            Some(&attach_receipt_artifact_id),
            None,
            None,
            None,
        )
        .await?;
        info!(
            continuation_id,
            attach_receipt_artifact_id,
            attach_receipt_sha256,
            "P086 live-handle attach receipt persisted"
        );

        // 8. Pre-prompt approval gate.
        let has_pending = db::repos::agent_work_continuations::has_pending_approval_for_run(
            &self.pool,
            &cont.run_id,
        )
        .await?;
        if has_pending {
            self.settle_p086_continuation_with_materialized_artifacts(
                &run,
                &stage_id,
                &provider,
                model,
                &cont,
                "failed",
                Some("approval_required"),
                None,
                worktree_root.as_deref().or(Some(workspace_root.as_str())),
                None,
            )
            .await?;
            return Ok(());
        }

        // 9. Acquire ordered runtime/worktree side-effect leases before provider send.
        insert_side_effect_ledger_row(
            &self.pool,
            continuation_id,
            &cont.idempotency_key,
            "runtime_lease",
            1,
            "committed",
            Some(&cont.request_fingerprint_sha256),
            None,
        )
        .await?;
        insert_side_effect_ledger_row(
            &self.pool,
            continuation_id,
            &cont.idempotency_key,
            "worktree_lease",
            2,
            "committed",
            Some(&cont.request_fingerprint_sha256),
            None,
        )
        .await?;

        // 10. Transition starting → running.
        update_continuation_status(&self.pool, continuation_id, "running", None).await?;
        db::repos::agent_work_continuations::refresh_supervised_worker_heartbeat(
            &self.pool,
            continuation_id,
            worker_pid,
            &daemon_generation_id,
        )
        .await?;

        // 11. Record provider_send side-effect ledger row before prompt (idempotent guard).
        let inserted = insert_side_effect_ledger_row(
            &self.pool,
            continuation_id,
            &cont.idempotency_key,
            "provider_send",
            3,
            "committed",
            Some(&cont.request_fingerprint_sha256),
            None,
        )
        .await?;
        if inserted == 0 {
            warn!(
                continuation_id,
                "ProcessContinuation: provider_send ledger row already exists; refusing duplicate provider send"
            );
            update_continuation_status(
                &self.pool,
                continuation_id,
                "needs_continuation_reconciliation",
                Some("duplicate_prompt_prevented"),
            )
            .await?;
            return Ok(());
        }

        let canonical_worktree_root = worktree_root.as_deref().unwrap_or(workspace_root.as_str());
        self.persist_p086_canonical_request_artifact(
            &run,
            &stage_id,
            &provider,
            model.clone(),
            &cont,
            &session_generation_id,
            canonical_worktree_root,
        )
        .await?;

        // 12. Durable prompt_sent transition before ACP call — prevents duplicate sends on replay.
        update_continuation_status(&self.pool, continuation_id, "prompt_sent", None).await?;
        db::repos::agent_work_continuations::refresh_supervised_worker_heartbeat(
            &self.pool,
            continuation_id,
            worker_pid,
            &daemon_generation_id,
        )
        .await?;

        // 13. Build the canonical P086 mode-reset continuation prompt.
        let continuation_prompt = Self::p086_continuation_prompt(
            &cont,
            &session_generation_id,
            ctx.provider_session_id.as_deref(),
            canonical_worktree_root,
        );

        // 14. Send the continuation prompt via the existing live ACP session.
        let exec_result = self
            .acp
            .execute(build_request(
                RequestMode::LivePrompt,
                continuation_prompt,
                ctx.provider_session_id.clone(),
            ))
            .await;

        // 15. Settle the continuation based on the ACP outcome.
        match exec_result {
            Ok(result) => {
                if self
                    .settle_p086_cancelled_after_provider_return(
                        &run,
                        &stage_id,
                        &provider,
                        model.clone(),
                        &cont,
                        Some(&result),
                        worktree_root.as_deref().or(Some(workspace_root.as_str())),
                    )
                    .await?
                {
                    info!(
                        continuation_id,
                        provider = provider,
                        "P086 continuation preserved cancellation after provider return"
                    );
                    return Ok(());
                }

                for next_status in ["observing", "worktree_observed", "finalizing"] {
                    let changed =
                        db::repos::agent_work_continuations::update_continuation_status_unless_cancelling(
                            &self.pool,
                            continuation_id,
                            next_status,
                            None,
                        )
                        .await?;
                    if changed == 0
                        && self
                            .settle_p086_cancelled_after_provider_return(
                                &run,
                                &stage_id,
                                &provider,
                                model.clone(),
                                &cont,
                                Some(&result),
                                worktree_root.as_deref().or(Some(workspace_root.as_str())),
                            )
                            .await?
                    {
                        info!(
                            continuation_id,
                            provider = provider,
                            next_status,
                            "P086 continuation preserved cancellation during post-provider finalization"
                        );
                        return Ok(());
                    }
                }

                let (final_status, failure_reason) = if result.status == AgentStatus::Completed {
                    ("succeeded", None)
                } else {
                    ("no_progress", Some("provider_incomplete"))
                };
                self.settle_p086_continuation_with_materialized_artifacts(
                    &run,
                    &stage_id,
                    &provider,
                    model.clone(),
                    &cont,
                    final_status,
                    failure_reason,
                    Some(&result),
                    worktree_root.as_deref().or(Some(workspace_root.as_str())),
                    None,
                )
                .await?;
                info!(
                    continuation_id,
                    final_status,
                    provider = provider,
                    "P086 continuation settled"
                );
            }
            Err(err) => {
                if self
                    .settle_p086_cancelled_after_provider_return(
                        &run,
                        &stage_id,
                        &provider,
                        model.clone(),
                        &cont,
                        None,
                        worktree_root.as_deref().or(Some(workspace_root.as_str())),
                    )
                    .await?
                {
                    info!(
                        continuation_id,
                        provider = provider,
                        "P086 continuation preserved cancellation after provider error"
                    );
                    return Ok(());
                }

                warn!(
                    continuation_id,
                    provider = provider,
                    error = %err,
                    "P086 continuation ACP call failed; settling to failed"
                );
                let failure_reason = if acp::input_context::is_input_context_error(&err) {
                    "input_context_preflight_failed"
                } else {
                    "provider_error"
                };
                self.settle_p086_continuation_with_materialized_artifacts(
                    &run,
                    &stage_id,
                    &provider,
                    model,
                    &cont,
                    "failed",
                    Some(failure_reason),
                    None,
                    worktree_root.as_deref().or(Some(workspace_root.as_str())),
                    None,
                )
                .await?;
            }
        }

        Ok(())
    }

    async fn run_generated_state_housekeeping_loop(self: Arc<Self>) {
        let config = GeneratedStateHousekeepingConfig::from_env();
        if !config.enabled {
            info!("Generated-state housekeeping disabled");
            return;
        }

        info!(
            interval_secs = config.interval.as_secs(),
            min_age_secs = config.min_age.as_secs(),
            "Generated-state housekeeping loop started"
        );

        loop {
            if let Err(error) = GeneratedStateHousekeeper::run_once(&self.pool, &config).await {
                warn!(error = %error, "Generated-state housekeeping failed");
            }
            sleep(config.interval).await;
        }
    }

    /// P017 Phase B: Engine-owned deadline expiry watchdog for mediation confirmations.
    /// Periodically checks for pending confirmations past their deadline_at and settles
    /// them as expired, which also settles the linked mediation as terminal_unverifiable.
    async fn run_mediation_expiry_watchdog(self: Arc<Self>) {
        let interval = Duration::from_secs(
            std::env::var("P017_MEDIATION_EXPIRY_CHECK_INTERVAL_SECS")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(60),
        );

        // CL-010: Use a longer interval when the flag is off to avoid
        // waking every 60s for no work. Check at 5x the normal interval.
        let disabled_interval = Duration::from_secs(interval.as_secs().saturating_mul(5).max(300));

        if !crate::mediation::feature_flag::is_phase_b_mediation_enabled() {
            info!(
                "P017 mediation expiry watchdog: Phase B not enabled, checking at reduced frequency"
            );
        }

        loop {
            if crate::mediation::feature_flag::is_phase_b_mediation_enabled() {
                sleep(interval).await;
            } else {
                sleep(disabled_interval).await;
                continue;
            }

            let now = chrono::Utc::now();
            // MF-PRE-ENABLE-001: Find candidates first, then expire + settle
            // each one atomically in a single IMMEDIATE transaction.
            match db::repos::lead_mediation_confirmations::find_pending_past_deadline(
                &self.pool, now,
            )
            .await
            {
                Ok(candidates) => {
                    if candidates.is_empty() {
                        continue;
                    }
                    let mut settled_count = 0u64;
                    for candidate in &candidates {
                        let now = chrono::Utc::now();
                        match self
                            .begin_executor_transaction(
                                "mediation.expire_and_settle",
                                format!("mediation.expire_and_settle:{}", candidate.id),
                            )
                            .await
                        {
                            Ok(mut tx) => {
                                // Expire the confirmation within the tx (CAS: only if still pending).
                                let rows =
                                    match db::repos::lead_mediation_confirmations::expire_one_tx(
                                        &mut tx,
                                        &candidate.id,
                                        now,
                                    )
                                    .await
                                    {
                                        Ok(r) => r,
                                        Err(e) => {
                                            warn!(
                                                confirmation_id = %candidate.id,
                                                error = %e,
                                                "Failed to expire confirmation in tx"
                                            );
                                            continue;
                                        }
                                    };
                                if rows == 0 {
                                    // Already resolved/expired by a concurrent path — skip.
                                    continue;
                                }
                                // Settle the linked mediation in the same tx.
                                if let Err(e) = crate::mediation::settlement::settle_expired_tx(
                                    &mut tx,
                                    &candidate.mediation_record_id,
                                    now,
                                )
                                .await
                                {
                                    warn!(
                                        confirmation_id = %candidate.id,
                                        mediation_id = %candidate.mediation_record_id,
                                        error = %e,
                                        "Failed to settle expired mediation in tx"
                                    );
                                    // tx drops without commit — both expire and settle are rolled back.
                                    continue;
                                }
                                if let Err(e) = tx.commit().await {
                                    warn!(
                                        confirmation_id = %candidate.id,
                                        error = %e,
                                        "Failed to commit expire+settle tx"
                                    );
                                    continue;
                                }
                                settled_count += 1;
                                info!(
                                    confirmation_id = %candidate.id,
                                    mediation_id = %candidate.mediation_record_id,
                                    "Atomically expired confirmation and settled mediation"
                                );
                            }
                            Err(e) => {
                                warn!(
                                    confirmation_id = %candidate.id,
                                    error = %e,
                                    "Failed to begin tx for expire+settle"
                                );
                            }
                        }
                    }
                    if settled_count > 0 {
                        info!(
                            count = settled_count,
                            "P017 mediation expiry watchdog: atomically expired and settled confirmations"
                        );
                    }
                }
                Err(e) => {
                    warn!(
                        error = %e,
                        "P017 mediation expiry watchdog: failed to check for expired confirmations"
                    );
                }
            }
        }
    }

    async fn mark_agent_execution_failed_if_running(
        &self,
        agent_execution_id: domain::ids::AgentExecutionId,
        item_id: &str,
        error_message: &str,
    ) {
        let result: Result<bool> = async {
            let mut tx = self
                .begin_executor_transaction(
                    "executor.close_failed_invoke_execution",
                    format!("close_failed_invoke_execution:{agent_execution_id}"),
                )
                .await?;
            let execution = agent_executions::find_by_id_tx(&mut tx, agent_execution_id).await?;
            let should_fail = execution
                .is_some_and(|execution| execution.status == AgentStatus::Running)
                && !work_items::host_interruption_cleanup_holds_attempt_tx(
                    &mut tx,
                    agent_execution_id,
                )
                .await?;
            if should_fail {
                agent_executions::update_completed_tx(
                    &mut tx,
                    agent_execution_id,
                    AgentStatus::Failed,
                    chrono::Utc::now(),
                )
                .await?;
            }
            tx.commit().await?;
            Ok(should_fail)
        }
        .await;
        match result {
            Ok(true) => warn!(
                item_id = %item_id, agent_execution_id = %agent_execution_id, failure = %error_message,
                "Closed stale running agent execution after InvokeAgent work item failure"
            ),
            Ok(false) => {}
            Err(error) => error!(
                item_id = %item_id, agent_execution_id = %agent_execution_id, error = %error,
                "Failed to close running agent execution after InvokeAgent work item failure"
            ),
        }
    }

    /// Claim and process the next pending work item. Returns `Ok(true)` if an
    /// item was processed, `Ok(false)` if the queue was empty.
    /// Intended for test use — the production path uses `start()`.
    pub async fn process_next_item(&self) -> Result<bool> {
        if self.maybe_recover_terminal_invoke_work_items().await? > 0 {
            return Ok(true);
        }
        match self.claim_next_processing_item().await? {
            Some(item) => {
                let item_id = item.id.clone();
                let kind = item.kind.clone();
                let claimed_agent_execution_id = if matches!(kind, WorkItemKind::InvokeAgent) {
                    claimed_agent_execution_id_from_invoke_item(&item)
                } else {
                    None
                };
                info!(item_id = %item_id, kind = %kind, "process_next_item: processing");
                match Box::pin(self.process_item(item)).await {
                    Ok(()) => {
                        if let Err(e) = self
                            .work_queue
                            .complete_attempt(&item_id, claimed_agent_execution_id)
                            .await
                        {
                            if is_transient_persistence_contention_error(&e) {
                                let message = e.to_string();
                                let requeued = self
                                    .work_queue
                                    .requeue_attempt_after_transient_persistence_contention(
                                        &item_id,
                                        &message,
                                        claimed_agent_execution_id,
                                    )
                                    .await?;
                                if requeued {
                                    warn!(item_id = %item_id, kind = %kind, error = %message, "Work item requeued after transient SQLite contention during completion");
                                    return Ok(true);
                                }
                            }
                            if let Err(fail_error) = self
                                .work_queue
                                .fail_attempt(&item_id, &e.to_string(), claimed_agent_execution_id)
                                .await
                            {
                                error!(
                                    item_id = %item_id,
                                    error = %fail_error,
                                    "Failed to mark work item failed after completion rejection"
                                );
                            }
                            return Err(e);
                        }
                        Ok(true)
                    }
                    Err(e) if is_work_item_requeued(&e) => {
                        info!(item_id = %item_id, kind = %kind, reason = %e, "Work item requeued");
                        Ok(true)
                    }
                    Err(e) if is_transient_persistence_contention_error(&e) => {
                        let message = e.to_string();
                        let requeued = self
                            .work_queue
                            .requeue_attempt_after_transient_persistence_contention(
                                &item_id,
                                &message,
                                claimed_agent_execution_id,
                            )
                            .await?;
                        if requeued {
                            warn!(item_id = %item_id, kind = %kind, error = %message, "Work item requeued after transient SQLite contention");
                            Ok(true)
                        } else {
                            self.work_queue
                                .fail_attempt(&item_id, &message, claimed_agent_execution_id)
                                .await?;
                            if let Some(agent_execution_id) = claimed_agent_execution_id {
                                self.mark_agent_execution_failed_if_running(
                                    agent_execution_id,
                                    &item_id,
                                    &message,
                                )
                                .await;
                            }
                            Err(e)
                        }
                    }
                    Err(e) => {
                        let message = e.to_string();
                        self.work_queue
                            .fail_attempt(&item_id, &message, claimed_agent_execution_id)
                            .await?;
                        if let Some(agent_execution_id) = claimed_agent_execution_id {
                            self.mark_agent_execution_failed_if_running(
                                agent_execution_id,
                                &item_id,
                                &message,
                            )
                            .await;
                        }
                        Err(e)
                    }
                }
            }
            None => Ok(false),
        }
    }

    fn should_run_terminal_invoke_recovery_sweep(&self) -> bool {
        let now = Instant::now();
        let mut last_sweep = match self.terminal_invoke_recovery_last_sweep.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        if last_sweep
            .as_ref()
            .is_some_and(|last| now.duration_since(*last) < TERMINAL_INVOKE_RECOVERY_SWEEP_INTERVAL)
        {
            return false;
        }
        *last_sweep = Some(now);
        true
    }

    async fn recover_terminal_invoke_work_items_once(&self, reason: &str) -> Result<u64> {
        let completed =
            work_items::complete_running_invoke_agents_with_terminal_valid_outputs_on_startup(
                &self.pool, reason,
            )
            .await?;
        if completed > 0 {
            warn!(
                completed,
                reason,
                "Recovered InvokeAgent work items whose agent executions already had valid outputs"
            );
            self.work_queue.refresh_scheduler_projection().await?;
        }
        Ok(completed)
    }

    async fn maybe_recover_terminal_invoke_work_items(&self) -> Result<u64> {
        if !self.should_run_terminal_invoke_recovery_sweep() {
            return Ok(0);
        }
        self.recover_terminal_invoke_work_items_once(
            "opportunistic_repair_completed_agent_valid_outputs",
        )
        .await
    }

    async fn claim_next_processing_item(&self) -> Result<Option<WorkItem>> {
        if let Some(item) = self.work_queue.claim_next().await? {
            return Ok(Some(item));
        }

        let capacity = invoke_agent_start_capacity_from_domain(
            &self.work_queue.invoke_agent_capacity_config(),
        );
        Ok(claim_next_invoke_agent_with_start_internal(
            &self.pool,
            &capacity,
            Some(self.db_writer.as_ref()),
        )
        .await?
        .map(|(_, item)| item))
    }

    async fn close_transient_invocation_session_after_settlement(
        &self,
        policy_decision: Option<&SessionPolicyDecision>,
        completed_at: chrono::DateTime<chrono::Utc>,
    ) {
        let Some(decision) = policy_decision else {
            return;
        };
        if !should_close_transient_invocation_session_after_settlement(Some(decision)) {
            return;
        }

        let generation_id = decision.generation.id.clone();
        let close_generation_id = generation_id.clone();
        match await_transient_invocation_close_with_timeout(
            self.acp.close_session(&close_generation_id),
            transient_invocation_session_close_timeout(),
        )
        .await
        {
            TransientInvocationCloseOutcome::Closed => {}
            TransientInvocationCloseOutcome::TimedOut => {
                warn!(
                    session_generation_id = %generation_id,
                    timeout_ms = transient_invocation_session_close_timeout().as_millis(),
                    "Timed out closing transient invocation ACP session after settlement; continuing settlement cleanup"
                );
            }
            TransientInvocationCloseOutcome::Failed(error) => {
                debug!(
                session_generation_id = %generation_id,
                error = %error,
                "Transient invocation ACP session was already absent during settlement close"
                );
            }
        }

        let tx_started = Instant::now();
        let mut tx = match self
            .begin_executor_transaction(
                "executor.close_transient_invocation_session",
                format!("executor.close_transient_invocation_session:{generation_id}"),
            )
            .await
        {
            Ok(tx) => tx,
            Err(error) => {
                warn!(
                    session_generation_id = %generation_id,
                    error = %error,
                    "Failed to start transient invocation session close transaction"
                );
                return;
            }
        };
        let generation = match sessions::find_generation_by_id_tx(&mut tx, &generation_id).await {
            Ok(generation) => generation,
            Err(error) => {
                warn!(
                    session_generation_id = %generation_id,
                    error = %error,
                    "Failed to load transient invocation session generation for close"
                );
                return;
            }
        };
        let Some(generation) = generation else {
            return;
        };
        if generation.status != domain::session::SessionGenerationStatus::Active {
            return;
        }

        let close_result = async {
            sessions::end_generation_tx(
                &mut tx,
                &generation_id,
                domain::session::SessionGenerationStatus::Closed,
                "transient_invocation_complete",
                completed_at,
            )
            .await?;
            sessions::set_active_generation_tx(&mut tx, &decision.lineage.id, None).await?;
            sessions::insert_event_tx(
                &mut tx,
                &domain::session::SessionEvent {
                    id: uuid::Uuid::new_v4().to_string(),
                    lineage_id: decision.lineage.id.clone(),
                    generation_id: generation_id.clone(),
                    event_type: domain::session::SessionEventType::Closed,
                    recorded_at: completed_at,
                    details_json: Some(
                        serde_json::json!({ "reason": "transient_invocation_complete" })
                            .to_string(),
                    ),
                },
            )
            .await?;
            tx.commit().await?;
            Result::<()>::Ok(())
        }
        .await;
        if let Err(error) = close_result {
            warn!(
                session_generation_id = %generation_id,
                error = %error,
                "Failed to mark transient invocation session generation closed"
            );
            return;
        }
        db::pool::log_write_transaction("executor.close_transient_invocation_session", tx_started);
    }

    async fn auto_requeue_active_prompt_close(
        &self,
        item: &WorkItem,
        claimed: &ClaimedInvokeAgentStart,
        policy_decision: Option<&SessionPolicyDecision>,
        run_id: RunId,
        stage_id: &str,
        agent_id: &str,
        provider: &str,
        error: &Error,
        completed_at: chrono::DateTime<chrono::Utc>,
        allow_auto_requeue: bool,
    ) -> Result<bool> {
        let message = error.to_string();
        if !is_active_prompt_closed_transport_error(&message) {
            return Ok(false);
        }

        // The host retry and this finalizer serialize on the same writer. A
        // stale invocation must not fail, complete, or requeue its replacement.
        let mut tx = self
            .begin_executor_transaction(
                "executor.active_prompt_close_recovery",
                format!(
                    "active_prompt_close_recovery:{}",
                    claimed.agent_execution_id
                ),
            )
            .await?;
        if work_items::host_interruption_retry_supersedes_claim_tx(
            &mut tx,
            &item.id,
            &claimed.artifact_claim_key,
        )
        .await?
        {
            tx.commit().await?;
            return Ok(true);
        }
        if !work_items::is_current_invoke_agent_attempt_tx(
            &mut tx,
            &item.id,
            claimed.agent_execution_id,
        )
        .await?
        {
            tx.commit()
                .await
                .context("commit non-owning active prompt close no-op")?;
            return Ok(true);
        }
        if !allow_auto_requeue
            || item.attempt_count >= ACTIVE_PROMPT_CLOSE_AUTO_RECOVERY_MAX_ATTEMPTS
        {
            // Settle before releasing the writer so host recovery cannot select
            // this execution in the gap before ordinary failure/P088 handling.
            agent_executions::update_completed_tx(
                &mut tx,
                claimed.agent_execution_id,
                AgentStatus::Failed,
                completed_at,
            )
            .await?;
            agent_execution_runtime_facts::upsert_tx(
                &mut tx,
                &runtime_facts_for_acp_error(claimed.agent_execution_id, error, completed_at),
            )
            .await?;
            tx.commit().await?;
            return Ok(false);
        }
        let requeued = work_items::requeue_running_invoke_agent_after_active_prompt_close_tx(
            &mut tx,
            &item.id,
            &claimed.artifact_claim_key,
            policy_decision.map(|decision| decision.generation.id.as_str()),
            completed_at,
            "active_prompt_transport_closed",
        )
        .await?;
        if !requeued {
            tx.commit()
                .await
                .context("commit unmatched active prompt close no-op")?;
            return Ok(false);
        }
        let runtime_facts =
            runtime_facts_for_acp_error(claimed.agent_execution_id, error, completed_at);
        agent_executions::update_completed_tx(
            &mut tx,
            claimed.agent_execution_id,
            AgentStatus::Failed,
            completed_at,
        )
        .await?;
        agent_execution_runtime_facts::upsert_tx(&mut tx, &runtime_facts).await?;
        if let Some(receipt) = acp::runtime_receipt_from_error(error) {
            let receipt_record = runtime_receipt_record_from_receipt(
                claimed.agent_execution_id,
                receipt,
                completed_at,
            )?;
            agent_execution_runtime_receipts::upsert_tx(&mut tx, &receipt_record).await?;
        }

        if let Some(decision) = policy_decision {
            sessions::end_generation_tx(
                &mut tx,
                &decision.generation.id,
                domain::session::SessionGenerationStatus::Invalidated,
                "active_prompt_transport_closed",
                completed_at,
            )
            .await?;
            sessions::insert_event_tx(
                &mut tx,
                &domain::session::SessionEvent {
                    id: uuid::Uuid::new_v4().to_string(),
                    lineage_id: decision.lineage.id.clone(),
                    generation_id: decision.generation.id.clone(),
                    event_type: domain::session::SessionEventType::Invalidated,
                    recorded_at: completed_at,
                    details_json: Some(
                        serde_json::json!({ "reason": "active_prompt_transport_closed" })
                            .to_string(),
                    ),
                },
            )
            .await?;
        }

        tx.commit().await?;
        if let Some(decision) = policy_decision {
            let _ = self.acp.close_session(&decision.generation.id).await;
        }
        if let Err(error) = self.work_queue.refresh_scheduler_projection().await {
            // Ownership has already transferred. A projection failure must not
            // route the old worker through fail(pending) after this commit.
            warn!(work_item_id = %item.id, error = %error, "Failed to refresh scheduler after active prompt requeue");
        }
        let _ = self
            .events
            .send(domain::events::DomainEvent::RuntimeStatusChanged {
                run_id,
                stage_id: stage_id.to_string(),
                agent_id: agent_id.to_string(),
                provider: provider.to_string(),
                event_kind: "session_requeued_after_transport_closed".to_string(),
            });
        warn!(
            run_id = %run_id,
            stage_id = %stage_id,
            agent_id = %agent_id,
            agent_execution_id = %claimed.agent_execution_id,
            work_item_id = %item.id,
            attempt_count = item.attempt_count,
            max_attempts = ACTIVE_PROMPT_CLOSE_AUTO_RECOVERY_MAX_ATTEMPTS,
            "ACP active prompt closed; requeued InvokeAgent with a fresh session"
        );
        Ok(true)
    }

    async fn auto_requeue_session_identity_conflict_before_prompt(
        &self,
        item: &WorkItem,
        claimed: &ClaimedInvokeAgentStart,
        policy_decision: Option<&SessionPolicyDecision>,
        run_id: RunId,
        stage_id: &str,
        agent_id: &str,
        provider: &str,
        error: &Error,
        completed_at: chrono::DateTime<chrono::Utc>,
    ) -> Result<bool> {
        let message = error.to_string();
        if !is_session_identity_conflict_error_message(&message)
            || item.attempt_count >= SESSION_IDENTITY_CONFLICT_AUTO_RECOVERY_MAX_ATTEMPTS
        {
            return Ok(false);
        }

        let runtime_facts =
            runtime_facts_for_acp_error(claimed.agent_execution_id, error, completed_at);
        agent_executions::update_completed(
            &self.pool,
            claimed.agent_execution_id,
            AgentStatus::Failed,
            completed_at,
        )
        .await?;
        agent_execution_runtime_facts::upsert(&self.pool, &runtime_facts).await?;
        if let Some(receipt) = acp::runtime_receipt_from_error(error) {
            let receipt_record = runtime_receipt_record_from_receipt(
                claimed.agent_execution_id,
                receipt,
                completed_at,
            )?;
            agent_execution_runtime_receipts::upsert(&self.pool, &receipt_record).await?;
        }

        if let Some(decision) = policy_decision {
            let _ = self.acp.close_session(&decision.generation.id).await;
            sessions::end_generation(
                &self.pool,
                &decision.generation.id,
                domain::session::SessionGenerationStatus::Invalidated,
                "session_identity_conflict_before_prompt",
                completed_at,
            )
            .await?;
            sessions::insert_event(
                &self.pool,
                &domain::session::SessionEvent {
                    id: uuid::Uuid::new_v4().to_string(),
                    lineage_id: decision.lineage.id.clone(),
                    generation_id: decision.generation.id.clone(),
                    event_type: domain::session::SessionEventType::Invalidated,
                    recorded_at: completed_at,
                    details_json: Some(
                        serde_json::json!({
                            "reason": "session_identity_conflict_before_prompt"
                        })
                        .to_string(),
                    ),
                },
            )
            .await?;
        }

        let requeued = work_items::requeue_running_invoke_agent_after_active_prompt_close(
            &self.pool,
            &item.id,
            &claimed.artifact_claim_key,
            policy_decision.map(|decision| decision.generation.id.as_str()),
            completed_at,
            "session_identity_conflict_before_prompt",
        )
        .await?;
        if !requeued {
            return Ok(false);
        }

        self.work_queue.refresh_scheduler_projection().await?;
        let _ = self
            .events
            .send(domain::events::DomainEvent::RuntimeStatusChanged {
                run_id,
                stage_id: stage_id.to_string(),
                agent_id: agent_id.to_string(),
                provider: provider.to_string(),
                event_kind: "session_requeued_after_identity_conflict".to_string(),
            });
        warn!(
            run_id = %run_id,
            stage_id = %stage_id,
            agent_id = %agent_id,
            agent_execution_id = %claimed.agent_execution_id,
            work_item_id = %item.id,
            attempt_count = item.attempt_count,
            max_attempts = SESSION_IDENTITY_CONFLICT_AUTO_RECOVERY_MAX_ATTEMPTS,
            "ACP session identity conflict before prompt; requeued InvokeAgent with a fresh session"
        );
        Ok(true)
    }

    async fn run_loop(self: &Arc<Self>) {
        info!("BackgroundExecutor: starting work loop");
        loop {
            if let Err(e) = self.maybe_recover_terminal_invoke_work_items().await {
                warn!(
                    error = %e,
                    "Failed to run terminal InvokeAgent recovery sweep"
                );
            }
            match self.claim_next_processing_item().await {
                Ok(Some(item)) => {
                    let item_id = item.id.clone();
                    let kind = item.kind.clone();
                    info!(item_id = %item_id, kind = %kind, "Processing work item");

                    // Spawn InvokeAgent items as concurrent tasks so parallel
                    // fan-out tasks run simultaneously (matches Swift TaskGroup).
                    // Other work item kinds run inline (fast, coordination-only).
                    if matches!(kind, WorkItemKind::InvokeAgent) {
                        let claimed_agent_execution_id =
                            claimed_agent_execution_id_from_invoke_item(&item);
                        let executor = Arc::clone(self);
                        tokio::spawn(async move {
                            match Box::pin(executor.process_item(item)).await {
                                Ok(()) => {
                                    if let Err(e) = executor
                                        .work_queue
                                        .complete_attempt(&item_id, claimed_agent_execution_id)
                                        .await
                                    {
                                        if is_transient_persistence_contention_error(&e) {
                                            let message = e.to_string();
                                            match executor
                                                .work_queue
                                                .requeue_attempt_after_transient_persistence_contention(
                                                    &item_id, &message, claimed_agent_execution_id,
                                                )
                                                .await
                                            {
                                                Ok(true) => {
                                                    warn!(item_id = %item_id, kind = %kind, error = %message, "Work item requeued after transient SQLite contention during completion");
                                                }
                                                Ok(false) => {
                                                    error!(item_id = %item_id, error = %message, "Transient SQLite contention during completion but work item was no longer running");
                                                }
                                                Err(e2) => {
                                                    error!(item_id = %item_id, error = %e2, "Failed to requeue work item after transient SQLite contention during completion");
                                                }
                                            }
                                        } else {
                                            error!(item_id = %item_id, error = %e, "Failed to mark work item complete");
                                            if let Err(e2) = executor
                                                .work_queue
                                                .fail_attempt(
                                                    &item_id,
                                                    &e.to_string(),
                                                    claimed_agent_execution_id,
                                                )
                                                .await
                                            {
                                                error!(item_id = %item_id, error = %e2, "Failed to mark work item failed after completion rejection");
                                            }
                                        }
                                    }
                                }
                                Err(e) if is_work_item_requeued(&e) => {
                                    info!(item_id = %item_id, kind = %kind, reason = %e, "Work item requeued");
                                }
                                Err(e) if is_transient_persistence_contention_error(&e) => {
                                    let message = e.to_string();
                                    match executor
                                        .work_queue
                                        .requeue_attempt_after_transient_persistence_contention(
                                            &item_id,
                                            &message,
                                            claimed_agent_execution_id,
                                        )
                                        .await
                                    {
                                        Ok(true) => {
                                            warn!(item_id = %item_id, kind = %kind, error = %message, "Work item requeued after transient SQLite contention");
                                        }
                                        Ok(false) => {
                                            if let Err(e2) = executor
                                                .work_queue
                                                .fail_attempt(
                                                    &item_id,
                                                    &message,
                                                    claimed_agent_execution_id,
                                                )
                                                .await
                                            {
                                                error!(item_id = %item_id, error = %e2, "Failed to mark work item failed after transient contention requeue no-op");
                                            } else if let Some(agent_execution_id) =
                                                claimed_agent_execution_id
                                            {
                                                executor
                                                    .mark_agent_execution_failed_if_running(
                                                        agent_execution_id,
                                                        &item_id,
                                                        &message,
                                                    )
                                                    .await;
                                            }
                                        }
                                        Err(e2) => {
                                            error!(item_id = %item_id, error = %e2, "Failed to requeue work item after transient SQLite contention");
                                        }
                                    }
                                }
                                Err(e) => {
                                    error!(item_id = %item_id, kind = %kind, error = %e, "Work item failed");
                                    if let Err(e2) = executor
                                        .work_queue
                                        .fail_attempt(
                                            &item_id,
                                            &e.to_string(),
                                            claimed_agent_execution_id,
                                        )
                                        .await
                                    {
                                        error!(item_id = %item_id, error = %e2, "Failed to mark work item failed");
                                    } else if let Some(agent_execution_id) =
                                        claimed_agent_execution_id
                                    {
                                        executor
                                            .mark_agent_execution_failed_if_running(
                                                agent_execution_id,
                                                &item_id,
                                                &e.to_string(),
                                            )
                                            .await;
                                    }
                                }
                            }
                        });
                    } else {
                        match Box::pin(self.process_item(item)).await {
                            Ok(()) => {
                                if let Err(e) = self.work_queue.complete(&item_id).await {
                                    if is_transient_persistence_contention_error(&e) {
                                        let message = e.to_string();
                                        match self
                                            .work_queue
                                            .requeue_after_transient_persistence_contention(
                                                &item_id, &message,
                                            )
                                            .await
                                        {
                                            Ok(true) => {
                                                warn!(item_id = %item_id, kind = %kind, error = %message, "Work item requeued after transient SQLite contention during completion");
                                            }
                                            Ok(false) => {
                                                error!(item_id = %item_id, error = %message, "Transient SQLite contention during completion but work item was no longer running");
                                            }
                                            Err(e2) => {
                                                error!(item_id = %item_id, error = %e2, "Failed to requeue work item after transient SQLite contention during completion");
                                            }
                                        }
                                    } else {
                                        error!(item_id = %item_id, error = %e, "Failed to mark work item complete");
                                        if let Err(e2) =
                                            self.work_queue.fail(&item_id, &e.to_string()).await
                                        {
                                            error!(item_id = %item_id, error = %e2, "Failed to mark work item failed after completion rejection");
                                        }
                                    }
                                }
                            }
                            Err(e) if is_work_item_requeued(&e) => {
                                info!(item_id = %item_id, kind = %kind, reason = %e, "Work item requeued");
                            }
                            Err(e) if is_transient_persistence_contention_error(&e) => {
                                let message = e.to_string();
                                match self
                                    .work_queue
                                    .requeue_after_transient_persistence_contention(
                                        &item_id, &message,
                                    )
                                    .await
                                {
                                    Ok(true) => {
                                        warn!(item_id = %item_id, kind = %kind, error = %message, "Work item requeued after transient SQLite contention");
                                    }
                                    Ok(false) => {
                                        if let Err(e2) =
                                            self.work_queue.fail(&item_id, &message).await
                                        {
                                            error!(item_id = %item_id, error = %e2, "Failed to mark work item failed after transient contention requeue no-op");
                                        }
                                    }
                                    Err(e2) => {
                                        error!(item_id = %item_id, error = %e2, "Failed to requeue work item after transient SQLite contention");
                                    }
                                }
                            }
                            Err(e) => {
                                error!(item_id = %item_id, kind = %kind, error = %e, "Work item failed");
                                if let Err(e2) =
                                    self.work_queue.fail(&item_id, &e.to_string()).await
                                {
                                    error!(item_id = %item_id, error = %e2, "Failed to mark work item failed");
                                }
                            }
                        }
                    }
                }
                Ok(None) => {
                    sleep(Duration::from_millis(100)).await;
                }
                Err(e) => {
                    error!(error = %e, "Error claiming next work item");
                    sleep(Duration::from_millis(500)).await;
                }
            }
        }
    }

    async fn process_item(&self, item: WorkItem) -> Result<()> {
        match item.kind {
            WorkItemKind::AdvanceRun => {
                let run_id = self.extract_run_id(&item)?;
                run_unresolved_effects_preflight(&self.pool, &run_id, "advance_run").await?;
                let payload = AdvanceRunPayloadV1::parse_json(&item.payload_json)
                    .with_context(|| format!("parse AdvanceRun payload {}", item.id))?;
                self.orchestrator.advance_run_from_payload(&payload).await?;
                self.backfill_delivery_receipt_if_eligible(run_id).await?;
                projections::rebuild_all_for_run(&self.pool, run_id).await?;
            }

            WorkItemKind::InvokeAgent => {
                let mut payload: serde_json::Value = serde_json::from_str(&item.payload_json)?;
                let run_id = self.extract_run_id(&item)?;
                let preclaimed_start = payload
                    .get("p058_claimed")
                    .map(|claimed| claimed_invoke_agent_start_from_payload(&item, claimed))
                    .transpose()?;

                if let Some(claimed) = preclaimed_start.as_ref() {
                    let execution =
                        agent_executions::find_by_id(&self.pool, claimed.agent_execution_id)
                            .await?
                            .ok_or_else(|| {
                                anyhow::anyhow!("preclaimed agent execution is missing")
                            })?;
                    if execution.status != AgentStatus::Running {
                        // boundary-no-op: terminal replay retains existing authorization and completion proof checks.
                        // A persistence retry may retain a terminal preclaim. Only
                        // finish queue settlement: complete_attempt still requires
                        // same-owner, valid-output proof, otherwise fail_attempt
                        // preserves the failure and schedules stage settlement.
                        // Never re-enter session policy or the provider for it.
                        return Ok(());
                    }
                }

                let stage_id = payload["stage_id"]
                    .as_str()
                    .ok_or_else(|| anyhow::anyhow!("InvokeAgent payload missing 'stage_id'"))?
                    .to_string();

                // P017: Owner-aware execution identity. Defaults to stage_execution
                // for backwards compatibility with all existing work items.
                let owner_kind = payload["owner_kind"]
                    .as_str()
                    .unwrap_or("stage_execution")
                    .to_string();
                let owner_id = payload["owner_id"].as_str().map(String::from);

                // MF-PRE-ENABLE-003: For mediation-owned executions, stage_execution_id
                // must remain None — never synthesize a fake StageExecutionId.
                let is_mediation_owned = owner_kind == "lead_conflict_mediation";

                let stage_execution_id_str = payload["stage_execution_id"]
                    .as_str()
                    .unwrap_or("")
                    .to_string();
                let stage_execution_id: Option<domain::ids::StageExecutionId> =
                    if stage_execution_id_str.is_empty() {
                        if is_mediation_owned {
                            if owner_id.is_none() {
                                return Err(anyhow::anyhow!(
                                    "Mediation-owned execution requires owner_id in payload"
                                ));
                            }
                            None
                        } else {
                            Some(domain::ids::StageExecutionId::new())
                        }
                    } else {
                        Some(
                            stage_execution_id_str
                                .parse()
                                .map_err(|e| anyhow::anyhow!("{}", e))?,
                        )
                    };

                let origin_stage_id = payload["origin_stage_id"].as_str().map(String::from);
                let origin_stage_execution_id = payload["origin_stage_execution_id"]
                    .as_str()
                    .map(String::from);
                let mediation_record_id = payload["mediation_record_id"].as_str().map(String::from);

                // agent_id defaults to the stage_id — a reasonable per-stage identifier.
                let agent_id = payload["agent_id"]
                    .as_str()
                    .unwrap_or(&stage_id)
                    .to_string();

                // provider is required — no "stub" fallback.
                let provider = payload["provider"]
                    .as_str()
                    .ok_or_else(|| {
                        anyhow::anyhow!(
                            "InvokeAgent payload missing 'provider' field; \
                             set CHAINWORKS_DEFAULT_PROVIDER or include 'provider' in the payload"
                        )
                    })?
                    .to_string();

                // Build the ACP request from the run record (workspace_root lives there).
                let run = db::repos::runs::find_by_id(&self.pool, run_id)
                    .await?
                    .ok_or_else(|| anyhow::anyhow!("Run not found: {}", run_id))?;
                if let Some(plan) = crate::command_handler::compile_run_plan_from_snapshot(&run)? {
                    crate::orchestrator::append_current_proposal_writer_backlog_context(
                        &plan,
                        &run,
                        &agent_id,
                        &mut payload,
                    )?;
                }
                // Use the prompt from the work item payload if provided
                // (workflow-driven runs include the agent's system prompt from YAML).
                let mut prompt = payload["prompt"]
                    .as_str()
                    .unwrap_or(&format!("Execute stage {} for run {}", stage_id, run_id))
                    .to_string();

                let model = payload["model"].as_str().map(String::from);
                let effort = payload["effort"].as_str().map(String::from);
                let task_name = payload["task_name"]
                    .as_str()
                    .unwrap_or(&stage_id)
                    .to_string();
                let task_inputs: Vec<String> =
                    serde_json::from_value(payload["task_inputs"].clone()).unwrap_or_default();
                let task_outputs: Vec<String> =
                    serde_json::from_value(payload["task_outputs"].clone()).unwrap_or_default();
                let backend_profile_id = payload["backend_profile_id"].as_str().map(String::from);
                let permission_profile = payload["permission_profile"].as_str().map(String::from);
                let skill_ref = payload["skill_ref"].as_str().map(String::from);
                let skill_role = payload["skill_role"].as_str().map(String::from);
                let skill_snapshot_hash = payload["skill_snapshot_hash"].as_str().map(String::from);
                let mut requested_mcp_server_ids: Vec<String> =
                    serde_json::from_value(payload["requested_mcp_server_ids"].clone())
                        .unwrap_or_default();
                let xcode_shim_injection_signal = payload["xcode_shim_injection_signal"]
                    .as_bool()
                    .unwrap_or(false);
                let requires_xcode_host_execution = payload["requires_xcode_host_execution"]
                    .as_bool()
                    .unwrap_or(false);
                let xcode_shim_required =
                    xcode_shim_injection_signal || requires_xcode_host_execution;
                let suppress_interactive_xcode_mcp =
                    suppress_interactive_review_xcode_mcp_for_invocation(
                        &agent_id,
                        payload["backend_profile_id"].as_str(),
                        payload["permission_profile"].as_str(),
                    );
                if suppress_interactive_xcode_mcp {
                    let before = requested_mcp_server_ids.len();
                    requested_mcp_server_ids.retain(|id| id != "xcode");
                    if requested_mcp_server_ids.len() != before {
                        warn!(
                            run_id = %run_id,
                            stage_id = %stage_id,
                            agent_id = %agent_id,
                            "Suppressing interactive Xcode MCP lease for read-only review/audit invocation"
                        );
                    }
                } else if ensure_xcode_mcp_requested_for_host_execution(
                    &mut requested_mcp_server_ids,
                    xcode_shim_required,
                    suppress_interactive_xcode_mcp,
                ) {
                    info!(
                        run_id = %run_id,
                        stage_id = %stage_id,
                        agent_id = %agent_id,
                        "Promoting Xcode host execution requirement to brokered Xcode MCP request"
                    );
                }
                let mut mcp_resolution = crate::mcp::resolve_mcp_servers(
                    &requested_mcp_server_ids,
                    backend_profile_id.as_deref(),
                    &provider,
                );
                let requested_mcp_extensions_json =
                    serde_json::to_string(&mcp_resolution.report.requested_extensions)?;
                let predicted_mcp_extensions_json =
                    serde_json::to_string(&mcp_resolution.report.predicted_effective_extensions)?;
                let predicted_mcp_runtime_ids_json =
                    serde_json::to_string(&mcp_resolution.report.predicted_effective_runtime_ids)?;
                let denied_mcp_extensions_json =
                    serde_json::to_string(&mcp_resolution.report.denied_extensions)?;
                let mcp_blocking_issues_json =
                    serde_json::to_string(&mcp_resolution.report.blocking_issues)?;
                let output_contract = payload["output_contract"].as_str().map(String::from);
                let max_turns = payload["max_turns"].as_i64();
                let temperature = payload["temperature"].as_f64();
                let worktree_write_enabled =
                    payload["worktree_write_enabled"].as_bool().unwrap_or(false);
                let worktree_strategy = payload["worktree_strategy"].as_str().map(String::from);
                let mut legacy_broad_discovery_policy: LegacyBroadDiscoveryPolicy = payload
                    .get("legacy_broad_discovery_policy")
                    .cloned()
                    .map(serde_json::from_value)
                    .transpose()
                    .map_err(|e| anyhow::anyhow!("parse legacy_broad_discovery_policy: {e}"))?
                    .unwrap_or_default();
                let session_reuse_scope = payload["session_reuse_scope"].as_str().map(String::from);
                let session_family_id = payload["session_family_id"].as_str().map(String::from);
                let xcode_broker_required = xcode_broker_required_for_invocation(
                    &requested_mcp_server_ids,
                    payload["xcode_broker_required"].as_bool().unwrap_or(false),
                    xcode_shim_required,
                    suppress_interactive_xcode_mcp,
                );
                let mut declared_outputs: Vec<DeclaredOutput> =
                    serde_json::from_value(payload["declared_outputs"].clone()).unwrap_or_default();
                let stage_degraded_output_policy: workflow::plan::DegradedOutputPolicy =
                    serde_json::from_value(payload["stage_degraded_output_policy"].clone())
                        .unwrap_or_default();

                let effective_working_directory = domain::execution_root::select_execution_root(
                    &run.workspace_root,
                    run.worktree_root.as_deref(),
                    worktree_write_enabled,
                    worktree_strategy.as_deref(),
                )?
                .to_owned();
                let workspace_mode = if worktree_write_enabled {
                    "write_enabled".to_string()
                } else {
                    "read_only".to_string()
                };
                crate::mcp::attach_xcode_broker_execution_context(
                    &mut mcp_resolution.payloads,
                    &effective_working_directory,
                    permission_profile.as_deref(),
                );
                let mut xcode_broker_contract_hash =
                    crate::mcp::xcode_broker_contract_hash(&mcp_resolution.payloads);
                let resolved_model = model.clone().unwrap_or_else(|| "default".into());
                let now = chrono::Utc::now();
                let agent_exec_id = preclaimed_start
                    .as_ref()
                    .map(|claimed| claimed.agent_execution_id)
                    .unwrap_or_else(domain::ids::AgentExecutionId::new);
                append_retry_operator_instruction_for_invocation(
                    &self.pool,
                    &payload,
                    &item.id,
                    run_id,
                    &stage_id,
                    stage_execution_id,
                    agent_exec_id,
                    &mut prompt,
                )
                .await?;
                if preclaimed_start.is_some() {
                    agent_executions::update_mcp_provenance(
                        &self.pool,
                        agent_exec_id,
                        backend_profile_id.as_deref(),
                        Some(&requested_mcp_extensions_json),
                        Some(&predicted_mcp_extensions_json),
                        Some(&predicted_mcp_runtime_ids_json),
                        Some(&denied_mcp_extensions_json),
                        Some(&mcp_blocking_issues_json),
                    )
                    .await?;
                }
                // P017: Owner-aware lineage. For mediation-owned executions, the
                // owner_id (mediation record id) is the lineage anchor; for stage-owned
                // executions, the stage_execution_id remains the lineage anchor.
                let owner_execution_lineage_id = if owner_kind == "lead_conflict_mediation" {
                    owner_id.clone().ok_or_else(|| {
                        anyhow::anyhow!("Mediation-owned execution requires owner_id in payload")
                    })?
                } else {
                    stage_execution_id
                        .ok_or_else(|| {
                            anyhow::anyhow!("Stage-owned execution requires stage_execution_id")
                        })?
                        .to_string()
                };
                let mut headless_preparation_error = None;
                let mut headless_project_selector = None;
                let headless_preparation = if self.acp.headless_xcode_enabled()
                    && (xcode_broker_required
                        || xcode_shim_required
                        || requires_xcode_host_execution)
                {
                    let selectors = mcp_resolution
                        .payloads
                        .iter()
                        .filter_map(|payload| match &payload.transport {
                            acp::ResolvedMcpServerTransport::XcodeBrokerIntent { intent } => {
                                Some(intent.xcode_pid_selector.clone())
                            }
                            _ => None,
                        })
                        .collect::<Vec<_>>();
                    let project_selector = selectors.first().cloned().flatten();
                    headless_project_selector = project_selector.clone();
                    let preparation_result = async {
                        anyhow::ensure!(
                            selectors.windows(2).all(|pair| pair[0] == pair[1]),
                            "headless_project_selector_conflict"
                        );
                        let journal =
                            Arc::new(crate::xcode_effect_journal::DbXcodeEffectJournal::new(
                                self.pool.clone(),
                                self.db_writer.clone(),
                                run_id.inner(),
                                owner_execution_lineage_id.clone(),
                            ));
                        self.acp
                            .prepare_headless_xcode(
                                acp::xcode_headless_runtime::HeadlessPreparationInput {
                                    run_id,
                                    invocation_id: agent_exec_id,
                                    owner_lineage: owner_execution_lineage_id.clone(),
                                    root: acp::execution_root::resolve_execution_root(
                                        &run.workspace_root,
                                        run.worktree_root.as_deref(),
                                        worktree_write_enabled,
                                        worktree_strategy.as_deref(),
                                    )?,
                                    project_selector: project_selector.clone(),
                                    permission_policy:
                                        crate::xcode_effect_journal::frozen_xcode_permission_policy(
                                            run.catalog_snapshot_json.as_deref(),
                                            permission_profile.as_deref(),
                                        )?,
                                    timeout: std::time::Duration::from_secs(24 * 60 * 60),
                                },
                                journal,
                            )
                            .await
                    }
                    .await;
                    match preparation_result {
                        Ok(prepared) => {
                            xcode_broker_contract_hash = Some(
                                domain::xcode_contract::canonical_digest(
                                    "cw.xcode.session.v1",
                                    &serde_json::json!({
                                        "broker_contract":xcode_broker_contract_hash,"headless_binding":prepared.binding_digest(),
                                    }),
                                )?,
                            );
                            Some(prepared)
                        }
                        Err(error) => {
                            headless_preparation_error = Some(error);
                            None
                        }
                    }
                } else {
                    None
                };
                let policy_input = SessionPolicyInput {
                    run_id: run_id.to_string(),
                    agent_id: agent_id.clone(),
                    provider: provider.clone(),
                    model: resolved_model.clone(),
                    working_directory: effective_working_directory.clone(),
                    workspace_mode: workspace_mode.clone(),
                    session_reuse_scope: session_reuse_scope.clone(),
                    session_family_id: session_family_id.clone(),
                    invocation_owner_key: {
                        let run_id_str = run_id.to_string();
                        invocation_owner_key(&InvocationOwnerKeyInput {
                            run_id: &run_id_str,
                            agent_id: &agent_id,
                            stage_lineage_id: &stage_id,
                            task_name: &task_name,
                            owner_execution_lineage_id: &owner_execution_lineage_id,
                        })
                    },
                    binding_fingerprint: binding_fingerprint(&BindingFingerprintInput {
                        agent_id: &agent_id,
                        provider: &provider,
                        model: model.as_deref(),
                        effort: effort.as_deref(),
                        prompt: &prompt,
                        working_directory: &effective_working_directory,
                        workspace_mode: &workspace_mode,
                        worktree_write_enabled,
                        worktree_strategy: worktree_strategy.as_deref(),
                        inputs: &task_inputs,
                        outputs: &task_outputs,
                        backend_profile: backend_profile_id.as_deref(),
                        permission_profile: permission_profile.as_deref(),
                        mcp_servers: &requested_mcp_server_ids,
                        xcode_broker_contract_hash: xcode_broker_contract_hash.as_deref(),
                        xcode_broker_required,
                        xcode_shim_injection_signal,
                        requires_xcode_host_execution,
                        skill_snapshot_hash: skill_snapshot_hash.as_deref(),
                        skill_ref: skill_ref.as_deref(),
                        skill_role: skill_role.as_deref(),
                        output_contract: output_contract.as_deref(),
                        max_turns,
                        temperature,
                    }),
                };

                let invocation_generation_required = headless_preparation_error.is_none()
                    && (session_reuse_scope.is_some() || !declared_outputs.is_empty());
                let mut policy_decision: Option<SessionPolicyDecision> =
                    if invocation_generation_required {
                        let d = ensure_policy(&self.pool, policy_input.clone()).await?;
                        let _ = self
                            .events
                            .send(domain::events::DomainEvent::SessionEventRecorded { run_id });
                        Some(d)
                    } else {
                        None
                    };
                if let Some(decision) = policy_decision.as_ref() {
                    if decision.should_reuse_live_session
                        && !self
                            .acp
                            .has_live_session(
                                &decision.generation.id,
                                decision.generation.provider_session_id.as_deref(),
                            )
                            .await
                    {
                        sessions::end_generation(
                            &self.pool,
                            &decision.generation.id,
                            domain::session::SessionGenerationStatus::Invalidated,
                            "transport_missing_live_handle",
                            now,
                        )
                        .await?;
                        sessions::insert_event(
                            &self.pool,
                            &domain::session::SessionEvent {
                                id: uuid::Uuid::new_v4().to_string(),
                                lineage_id: decision.lineage.id.clone(),
                                generation_id: decision.generation.id.clone(),
                                event_type: domain::session::SessionEventType::Invalidated,
                                recorded_at: now,
                                details_json: Some(
                                    serde_json::json!({ "reason": "transport_missing_live_handle" })
                                        .to_string(),
                                ),
                            },
                        )
                        .await?;
                        let d = ensure_policy(&self.pool, policy_input.clone()).await?;
                        let _ = self
                            .events
                            .send(domain::events::DomainEvent::SessionEventRecorded { run_id });
                        policy_decision = Some(d);
                    }
                }
                let xcode_shim_generation_to_invalidate =
                    if should_force_fresh_generation_for_xcode_shim(
                        policy_decision.as_ref(),
                        xcode_shim_required,
                    ) {
                        policy_decision.as_ref().map(|decision| {
                            (decision.lineage.id.clone(), decision.generation.id.clone())
                        })
                    } else {
                        None
                    };
                if let Some((lineage_id, generation_id)) = xcode_shim_generation_to_invalidate {
                    sessions::end_generation(
                        &self.pool,
                        &generation_id,
                        domain::session::SessionGenerationStatus::Invalidated,
                        XCODE_SHIM_REQUIRES_FRESH_SESSION_REASON,
                        now,
                    )
                    .await?;
                    sessions::insert_event(
                        &self.pool,
                        &domain::session::SessionEvent {
                            id: uuid::Uuid::new_v4().to_string(),
                            lineage_id,
                            generation_id,
                            event_type: domain::session::SessionEventType::Invalidated,
                            recorded_at: now,
                            details_json: Some(
                                serde_json::json!({
                                    "reason": XCODE_SHIM_REQUIRES_FRESH_SESSION_REASON
                                })
                                .to_string(),
                            ),
                        },
                    )
                    .await?;
                    let d = ensure_policy(&self.pool, policy_input.clone()).await?;
                    let _ = self
                        .events
                        .send(domain::events::DomainEvent::SessionEventRecorded { run_id });
                    policy_decision = Some(d);
                }
                if let Some(decision) = policy_decision.as_ref() {
                    info!(
                        run_id = %run_id,
                        stage_id = %stage_id,
                        agent_id = %agent_id,
                        lineage_id = %decision.lineage.id,
                        generation_id = %decision.generation.id,
                        disposition = ?decision.disposition,
                        reuse_live_session = decision.should_reuse_live_session,
                        "Session policy evaluated"
                    );
                    let close_outcomes = close_invalidated_acp_sessions(
                        &decision.invalidated_generation_ids,
                        |generation_id| {
                            let acp = self.acp.clone();
                            async move { acp.close_session(&generation_id).await }
                        },
                    )
                    .await;
                    for (generation_id, outcome) in close_outcomes {
                        match outcome {
                            Ok(()) => debug!(
                                run_id = %run_id,
                                stage_id = %stage_id,
                                agent_id = %agent_id,
                                invalidated_session_generation_id = %generation_id,
                                "Closed invalidated ACP session after session policy decision"
                            ),
                            Err(error) => warn!(
                                run_id = %run_id,
                                stage_id = %stage_id,
                                agent_id = %agent_id,
                                invalidated_session_generation_id = %generation_id,
                                error = %error,
                                "Failed to close invalidated ACP session after session policy decision"
                            ),
                        }
                    }
                }
                if let (Some(claimed), Some(decision)) =
                    (preclaimed_start.as_ref(), policy_decision.as_ref())
                {
                    let disposition = serde_json::to_value(&decision.disposition)
                        .ok()
                        .and_then(|value| value.as_str().map(String::from));
                    agent_executions::update_session_policy(
                        &self.pool,
                        claimed.agent_execution_id,
                        Some(&decision.lineage.id),
                        Some(&decision.generation.id),
                        decision
                            .generation
                            .rehydrated_from_checkpoint_artifact_id
                            .as_deref(),
                        Some(&decision.generation.invocation_owner_key),
                        disposition.as_deref(),
                        decision.session_reset_reason.as_deref(),
                    )
                    .await?;
                    artifact_contracts::update_source_generation_claim_session(
                        &self.pool,
                        &claimed.artifact_claim_key,
                        Some(&decision.generation.id),
                    )
                    .await?;

                    agent_execution_runtime_facts::update_session_reuse_reason(
                        &self.pool,
                        agent_exec_id,
                        &session_reuse_reason_for_policy_decision(decision),
                        now,
                    )
                    .await?;
                }
                if let Some(decision) = policy_decision.as_ref() {
                    self.persist_session_checkpoint_artifact_if_needed(
                        &run,
                        &stage_id,
                        &agent_id,
                        &provider,
                        model.clone(),
                        &prompt,
                        now,
                        decision,
                    )
                    .await?;
                }

                if preclaimed_start.is_none() {
                    let agent_exec = domain::agent::AgentExecution {
                        id: agent_exec_id,
                        stage_execution_id,
                        agent_id: agent_id.clone(),
                        provider: provider.clone(),
                        model: model.clone(),
                        status: domain::agent::AgentStatus::Running,
                        started_at: now,
                        completed_at: None,
                        owner_execution_lineage_id: Some(owner_execution_lineage_id.clone()),
                        session_lineage_id: policy_decision
                            .as_ref()
                            .map(|decision| decision.lineage.id.clone()),
                        session_generation_id: policy_decision
                            .as_ref()
                            .map(|decision| decision.generation.id.clone()),
                        rehydrated_from_checkpoint_artifact_id: policy_decision.as_ref().and_then(
                            |decision| {
                                decision
                                    .generation
                                    .rehydrated_from_checkpoint_artifact_id
                                    .clone()
                            },
                        ),
                        invocation_owner_key: policy_decision
                            .as_ref()
                            .map(|decision| decision.generation.invocation_owner_key.clone()),
                        session_reuse_scope: session_reuse_scope.clone(),
                        session_family_id: session_family_id.clone(),
                        session_reuse_disposition: policy_decision.as_ref().and_then(|decision| {
                            serde_json::to_value(&decision.disposition)
                                .ok()
                                .and_then(|value| value.as_str().map(String::from))
                        }),
                        session_reset_reason: policy_decision
                            .as_ref()
                            .and_then(|decision| decision.session_reset_reason.clone()),
                        backend_profile_id: backend_profile_id.clone(),
                        requested_mcp_extensions_json: Some(requested_mcp_extensions_json.clone()),
                        predicted_mcp_extensions_json: Some(predicted_mcp_extensions_json.clone()),
                        predicted_mcp_runtime_ids_json: Some(
                            predicted_mcp_runtime_ids_json.clone(),
                        ),
                        actual_mcp_extensions_json: None,
                        actual_mcp_runtime_ids_json: None,
                        denied_mcp_extensions_json: Some(denied_mcp_extensions_json.clone()),
                        mcp_blocking_issues_json: Some(mcp_blocking_issues_json.clone()),
                        actual_mcp_observation_json: None,
                        actual_xcode_runtime_observation_json: None,
                        mcp_session_startup_latency_ms: None,
                        owner_kind: Some(owner_kind.clone()),
                        // MF-PRE-ENABLE-003: For mediation-owned executions, owner_id
                        // must come from the payload — never fall back to synthetic stage ID.
                        owner_id: if is_mediation_owned {
                            owner_id.clone()
                        } else {
                            owner_id
                                .clone()
                                .or_else(|| stage_execution_id.map(|id| id.to_string()))
                        },
                        lead_mediation_record_id: mediation_record_id.clone(),
                        origin_stage_execution_id: origin_stage_execution_id.clone(),
                        // P017 R4 / API-002: cost & transcript filled in by
                        // update_attempt_attribution_tx after the provider
                        // returns; insertion-time row holds None.
                        total_cost_cents: None,
                        input_tokens: None,
                        output_tokens: None,
                        cached_input_tokens: None,
                        transcript_artifact_id: None,
                        actual_toolchain_mapping_diagnostics_json: None,
                        escalation_policy_id: None,
                        escalation_policy_hash: None,
                        escalation_tier_id: None,
                        escalation_tier_kind_raw: None,
                        escalation_trigger_raw: None,
                        escalation_digest_version: None,
                        escalation_ledger_id: None,
                    };
                    agent_executions::insert(&self.pool, &agent_exec).await?;
                }

                if let Some(error) = headless_preparation_error {
                    let failed_at = chrono::Utc::now();
                    let facts = runtime_facts_for_headless_preparation_error(
                        agent_exec_id,
                        &error,
                        headless_project_selector.as_deref(),
                        failed_at,
                    );
                    let mut tx = self
                        .begin_executor_transaction(
                            "executor.headless_prelaunch_failed",
                            format!("headless_prelaunch_failed:{agent_exec_id}"),
                        )
                        .await?;
                    let still_running = agent_executions::find_by_id_tx(&mut tx, agent_exec_id)
                        .await?
                        .is_some_and(|execution| execution.status == AgentStatus::Running);
                    let current_attempt = preclaimed_start.is_none()
                        || work_items::is_current_invoke_agent_attempt_tx(
                            &mut tx,
                            &item.id,
                            agent_exec_id,
                        )
                        .await?;
                    if still_running
                        && current_attempt
                        && !work_items::host_interruption_cleanup_holds_attempt_tx(
                            &mut tx,
                            agent_exec_id,
                        )
                        .await?
                    {
                        agent_execution_runtime_facts::upsert_tx(&mut tx, &facts).await?;
                        agent_executions::update_completed_tx(
                            &mut tx,
                            agent_exec_id,
                            AgentStatus::Failed,
                            failed_at,
                        )
                        .await?;
                    }
                    tx.commit().await?;
                    // Existing work failure schedules stage settlement; no provider or
                    // session policy was started for this rejected preparation.
                    return Err(error);
                }

                // Reconcile pre-claimed agent execution with freshly evaluated session policy.
                // When InvokeAgent items are claimed via claim_next_invoke_agent_with_start,
                // the agent execution row is created without session policy data. Update it now.
                if let (Some(claimed), Some(decision)) =
                    (preclaimed_start.as_ref(), policy_decision.as_ref())
                {
                    let disposition = serde_json::to_value(&decision.disposition)
                        .ok()
                        .and_then(|value| value.as_str().map(String::from));
                    agent_executions::update_session_policy(
                        &self.pool,
                        claimed.agent_execution_id,
                        Some(&decision.lineage.id),
                        Some(&decision.generation.id),
                        decision
                            .generation
                            .rehydrated_from_checkpoint_artifact_id
                            .as_deref(),
                        Some(&decision.generation.invocation_owner_key),
                        disposition.as_deref(),
                        decision.session_reset_reason.as_deref(),
                    )
                    .await?;
                    artifact_contracts::update_source_generation_claim_session(
                        &self.pool,
                        &claimed.artifact_claim_key,
                        Some(&decision.generation.id),
                    )
                    .await?;

                    agent_execution_runtime_facts::update_session_reuse_reason(
                        &self.pool,
                        agent_exec_id,
                        &session_reuse_reason_for_policy_decision(decision),
                        now,
                    )
                    .await?;
                }

                if !mcp_resolution.report.blocking_issues.is_empty() {
                    let completed_at = chrono::Utc::now();
                    agent_executions::update_completed(
                        &self.pool,
                        agent_exec_id,
                        AgentStatus::Failed,
                        completed_at,
                    )
                    .await?;
                    let blocked_actual_extensions_json = "[]".to_string();
                    let blocked_actual_runtime_ids_json = "[]".to_string();
                    let blocked_actual_observation_json = serde_json::to_string(
                        &serde_json::json!({
                            "source": "mcp_resolution_blocked_before_session_new",
                            "trust_level": "authoritative_no_session",
                            "actual_equals_predicted": false,
                            "provider_session_id": serde_json::Value::Null,
                            "actual_extensions": [],
                            "actual_runtime_ids": [],
                            "requested_extensions": mcp_resolution.report.requested_extensions.clone(),
                            "predicted_extensions": mcp_resolution.report.predicted_effective_extensions.clone(),
                            "predicted_runtime_ids": mcp_resolution.report.predicted_effective_runtime_ids.clone(),
                            "denied_extensions": mcp_resolution.report.denied_extensions.clone(),
                            "blocking_issues": mcp_resolution.report.blocking_issues.clone(),
                            "notes": [
                                "ACP session/new was not attempted because MCP resolution failed closed before runtime startup."
                            ],
                        }),
                    )?;
                    agent_executions::update_mcp_actual(
                        &self.pool,
                        agent_exec_id,
                        Some(&blocked_actual_extensions_json),
                        Some(&blocked_actual_runtime_ids_json),
                        Some(&blocked_actual_observation_json),
                        None,
                    )
                    .await?;
                    let Some(stage_execution_id) = stage_execution_id else {
                        if let Some(med_id) = mediation_record_id.as_deref() {
                            let mut tx = self
                                .begin_executor_transaction(
                                    "mediation.mcp_resolution_blocked",
                                    format!("mediation.mcp_resolution_blocked:{med_id}"),
                                )
                                .await?;
                            let _ = db::repos::lead_conflict_mediations::update_status_tx(
                                &mut tx,
                                med_id,
                                "terminal_unverifiable",
                                Some("mcp_resolution_blocked"),
                                Some("clone_or_manual_fallback"),
                                completed_at,
                            )
                            .await?;
                            tx.commit().await?;
                        }
                        projections::rebuild_all_for_run(&self.pool, run_id).await?;
                        return Ok(());
                    };
                    crate::recovery::persist_failed_stage_recovery_snapshot(
                        &self.pool,
                        stage_execution_id,
                        completed_at,
                    )
                    .await?;
                    let evidence_artifact =
                        crate::evidence::build_and_persist_failed_stage_evidence(
                            &self.pool,
                            crate::evidence::FailedStageEvidenceInput {
                                run: &run,
                                stage_id: &stage_id,
                                stage_execution_id,
                                agent_id: &agent_id,
                                agent_execution_id: agent_exec_id,
                                provider: &provider,
                                model: model.clone(),
                                failed_at: completed_at,
                                db_writer: Some(self.db_writer.as_ref()),
                            },
                        )
                        .await?;
                    let _ = self
                        .events
                        .send(domain::events::DomainEvent::ArtifactCreated {
                            run_id,
                            artifact_id: evidence_artifact.id,
                        });
                    stages::settle(
                        &self.pool,
                        stage_execution_id,
                        domain::stage::StageSettlementKind::Failed,
                        completed_at,
                    )
                    .await?;
                    let _ = self
                        .events
                        .send(domain::events::DomainEvent::RuntimeStatusChanged {
                            run_id,
                            stage_id: stage_id.clone(),
                            agent_id: agent_id.clone(),
                            provider: provider.clone(),
                            event_kind: "mcp_resolution_blocked".to_string(),
                        });
                    let _ = self
                        .events
                        .send(domain::events::DomainEvent::StageStatusChanged {
                            run_id,
                            stage_execution_id,
                            status: domain::stage::StageStatus::Failed,
                        });
                    projections::rebuild_all_for_run(&self.pool, run_id).await?;
                    self.work_queue
                        .enqueue(
                            WorkItemKind::AdvanceRun,
                            Some(run_id),
                            None,
                            serde_json::json!({ "run_id": run_id.to_string() }),
                        )
                        .await?;
                    info!(
                        run_id = %run_id,
                        stage_id = %stage_id,
                        agent_id = %agent_id,
                        blocking_issues = ?mcp_resolution.report.blocking_issues,
                        "InvokeAgent blocked before ACP startup by MCP resolution"
                    );
                    return Ok(());
                }

                if self.is_release_agent(&agent_id) {
                    let stage_execution_id = stage_execution_id.ok_or_else(|| {
                        anyhow::anyhow!("Release agent execution requires stage_execution_id")
                    })?;
                    // Native release path: bypass ACP entirely and execute the
                    // deterministic git/publish services.
                    return self
                        .process_release_agent(
                            run_id,
                            run,
                            stage_id,
                            stage_execution_id,
                            agent_exec_id,
                            agent_id,
                            provider,
                            model,
                        )
                        .await;
                }

                let stage_attempt_number = if let Some(stage_execution_id) = stage_execution_id {
                    stages::find_by_id(&self.pool, stage_execution_id)
                        .await?
                        .map(|stage| stage.attempt_number)
                        .unwrap_or(1)
                } else {
                    1
                };
                let mut discovery_override_status =
                    if legacy_broad_discovery_policy.allows_broad_discovery() {
                        "workflow_opt_in".to_string()
                    } else {
                        "not_requested".to_string()
                    };
                if !legacy_broad_discovery_policy.allows_broad_discovery()
                    && stage_execution_id.is_some()
                {
                    let stage_execution_id = stage_execution_id.expect("checked is_some");
                    let mut tx = self
                        .begin_executor_transaction(
                            "executor.consume_legacy_discovery_override",
                            format!(
                                "executor.consume_legacy_discovery_override:{stage_execution_id}"
                            ),
                        )
                        .await?;
                    if let Some(override_row) =
                        legacy_discovery_overrides::consume_pending_for_stage_tx(
                            &mut tx,
                            run_id,
                            &stage_id,
                            stage_execution_id,
                            stage_attempt_number,
                        )
                        .await?
                    {
                        legacy_broad_discovery_policy = override_row.requested_policy;
                        discovery_override_status = "consumed".to_string();
                        warn!(
                            run_id = %run_id,
                            stage_id = %stage_id,
                            stage_execution_id = %stage_execution_id,
                            attempt = stage_attempt_number,
                            override_id = %override_row.override_id,
                            "P053 legacy broad discovery override consumed for this prompt"
                        );
                    }
                    tx.commit().await?;
                }

                let has_existing_approved_proposal = artifacts::list_by_run(&self.pool, run_id)
                    .await?
                    .iter()
                    .any(|artifact| artifact.name == APPROVED_PROPOSAL_OUTPUT_NAME);
                let p039_owned_snapshot =
                    crate::run_carry_forward::approval::owns_preparation_snapshot(
                        &self.pool, run_id, &stage_id, &task_name,
                    )
                    .await?;
                let suppressed_approved_proposal = if p039_owned_snapshot {
                    suppress_engine_owned_approved_proposal_output(
                        &mut declared_outputs,
                        &mut prompt,
                    )
                } else {
                    suppress_duplicate_approved_proposal_output(
                        &mut declared_outputs,
                        &mut prompt,
                        &stage_id,
                        &task_name,
                        has_existing_approved_proposal,
                        run.workflow_snapshot_json.as_deref(),
                    )
                };
                if suppressed_approved_proposal {
                    warn!(
                        run_id = %run_id,
                        stage_id = %stage_id,
                        task_name = %task_name,
                        attempt = stage_attempt_number,
                        "Suppressing duplicate agent-returned approved_proposal to preserve frozen implementation handoff"
                    );
                }
                let expected_output_paths: Vec<String> = declared_outputs
                    .iter()
                    .flat_map(|declared| {
                        std::iter::once(declared.target_path.clone())
                            .chain(declared.companion_path.clone().into_iter())
                    })
                    .collect();
                let expected_outputs = build_expected_output_specs(
                    &declared_outputs,
                    &run.workspace_root,
                    run.worktree_root.as_deref(),
                    run.chainworks_meta_root.as_deref(),
                    worktree_write_enabled,
                );

                let execution_prompt = if policy_decision.is_some() || !declared_outputs.is_empty()
                {
                    prompt_with_runtime_invocation_contract(
                        prompt.clone(),
                        RuntimeInvocationContractInput {
                            run_id: run_id.to_string(),
                            stage_id: stage_id.clone(),
                            stage_execution_id: stage_execution_id
                                .map(|id| id.to_string())
                                .unwrap_or_else(|| owner_execution_lineage_id.clone()),
                            agent_execution_id: agent_exec_id.to_string(),
                            work_item_id: item.id.clone(),
                            session_generation_id: policy_decision
                                .as_ref()
                                .map(|decision| decision.generation.id.clone()),
                            session_reuse_disposition: policy_decision.as_ref().and_then(
                                |decision| {
                                    serde_json::to_value(&decision.disposition)
                                        .ok()
                                        .and_then(|value| value.as_str().map(String::from))
                                },
                            ),
                            declared_outputs: &declared_outputs,
                            generated_run_state_path: expected_outputs
                                .iter()
                                .find(|spec| {
                                    crate::contracts::is_control_plane_run_state_spec(spec)
                                })
                                .map(|spec| spec.target_path.as_str()),
                        },
                    )
                } else {
                    prompt.clone()
                };
                let estimated_prompt_tokens =
                    std::cmp::max(1_i64, (execution_prompt.chars().count() as i64) / 4);
                let reuse_existing_session = should_reuse_existing_invocation_session(
                    policy_decision
                        .as_ref()
                        .map(|decision| decision.should_reuse_live_session)
                        .unwrap_or(false),
                    xcode_shim_required,
                );
                let mut req = acp::ExecutionRequest {
                    agent_execution_id: Some(agent_exec_id),
                    run_id,
                    stage_execution_id: stage_execution_id.map(|id| id.to_string()),
                    stage_id: stage_id.clone(),
                    attempt_number: u32::try_from(stage_attempt_number).unwrap_or(1),
                    agent_id: agent_id.clone(),
                    provider: provider.clone(),
                    model: model.clone(),
                    effort,
                    workspace_root: run.workspace_root.clone(),
                    prompt: execution_prompt,
                    worktree_root: run.worktree_root.clone(),
                    worktree_write_enabled,
                    worktree_strategy,
                    expected_output_paths,
                    expected_outputs: expected_outputs.clone(),
                    keep_session_alive: should_keep_invocation_session_alive(
                        policy_decision.as_ref(),
                        !declared_outputs.is_empty(),
                    ),
                    reuse_existing_session,
                    session_generation_id: policy_decision
                        .as_ref()
                        .map(|decision| decision.generation.id.clone()),
                    provider_session_id: provider_session_id_for_invocation_request(
                        policy_decision.as_ref(),
                        reuse_existing_session,
                    ),
                    provider_runtime_home: None,
                    mcp_servers: mcp_resolution.payloads,
                    chainworks_meta_root: run.chainworks_meta_root.clone(),
                    legacy_broad_discovery_policy: legacy_broad_discovery_policy.clone(),
                    xcode_shim_injection_signal,
                    requires_xcode_host_execution,
                    // P017: owner-aware execution identity from payload.
                    // MF-PRE-ENABLE-003: For mediation-owned executions, owner_id and
                    // origin_stage_execution_id must not fall back to synthetic stage IDs.
                    owner_kind: owner_kind.clone(),
                    owner_id: if is_mediation_owned {
                        owner_id.clone()
                    } else {
                        owner_id
                            .clone()
                            .or_else(|| stage_execution_id.map(|id| id.to_string()))
                    },
                    origin_stage_id: origin_stage_id.clone().or_else(|| Some(stage_id.clone())),
                    origin_stage_execution_id: if is_mediation_owned {
                        origin_stage_execution_id.clone()
                    } else {
                        origin_stage_execution_id
                            .clone()
                            .or_else(|| stage_execution_id.map(|id| id.to_string()))
                    },
                    mediation_record_id: mediation_record_id.clone(),
                    toolchain_home: None,
                    toolchain_go_scope_enabled: false,
                    approved_metadata_root: None,
                    p079_repair_canonical_paths: None,
                    input_manifest: None,
                };
                if let Some(prepared) = &headless_preparation {
                    self.acp.commit_headless_xcode(prepared, &req)?;
                }
                let p088_code_writer_completion_candidate =
                    agent_id == "code_writer" && !declared_outputs.is_empty();
                let p088_operator_retry_completion_recovery = p088_code_writer_completion_candidate
                    && payload_requests_p088_operator_retry_completion_recovery(&payload);
                let mut p088_pre_original_fingerprint_path: Option<String> = None;
                let p088_pre_original_fingerprint = if p088_code_writer_completion_candidate
                    && worktree_write_enabled
                {
                    match capture_worktree_fingerprint_v1(WorktreeFingerprintInput {
                        worktree_root: PathBuf::from(&effective_working_directory),
                        run_id: run_id.to_string(),
                        stage_execution_id: stage_execution_id
                            .map(|id| id.to_string())
                            .unwrap_or_else(|| stage_id.clone()),
                        agent_execution_id: agent_exec_id.to_string(),
                        session_generation_id: req
                            .session_generation_id
                            .clone()
                            .unwrap_or_else(|| "none".to_string()),
                        capture_phase: CapturePhase::PreOriginalPrompt,
                        active_proposal_id: Some("088".to_string()),
                        baseline: None,
                    })
                    .await
                    {
                        Ok(fingerprint) => {
                            p088_pre_original_fingerprint_path = persist_p088_worktree_fingerprint(
                                &run.artifact_root,
                                agent_exec_id,
                                &fingerprint,
                            )
                            .await
                            .ok();
                            Some(fingerprint)
                        }
                        Err(error) => {
                            warn!(
                                run_id = %run_id,
                                stage_id = %stage_id,
                                agent_id = %agent_id,
                                agent_execution_id = %agent_exec_id,
                                error = %error,
                                "P088 pre-original worktree fingerprint capture failed"
                            );
                            None
                        }
                    }
                } else {
                    None
                };
                let admission = match crate::run_carry_forward::launch::approve_metadata_root(
                    &self.pool, &mut req,
                )
                .await
                {
                    Ok(()) => acp::input_context::bind_request_manifest(&mut req),
                    Err(error) => Err(error),
                };
                if admission.is_ok() {
                    let _ = self
                        .events
                        .send(domain::events::DomainEvent::RuntimeStatusChanged {
                            run_id,
                            stage_id: stage_id.clone(),
                            agent_id: agent_id.clone(),
                            provider: provider.clone(),
                            event_kind: "session_started".to_string(),
                        });
                }

                let execution_result = match admission {
                    Ok(()) => {
                        match crate::run_carry_forward::approval::before_execution(&self.pool, &req)
                            .await
                        {
                            Ok(()) => self.acp.execute(req.clone()).await,
                            Err(error) => Err(error),
                        }
                    }
                    Err(error) => Err(error),
                };
                let mut result = match execution_result {
                    Ok(result) => result,
                    Err(error) => {
                        let completed_at = chrono::Utc::now();
                        if acp::input_context::is_input_context_error(&error) {
                            let runtime_facts =
                                runtime_facts_for_acp_error(agent_exec_id, &error, completed_at);
                            let persistence_result: Result<()> = async {
                                let mut tx = self
                                    .begin_executor_transaction(
                                        "executor.input_context_preflight_failed",
                                        format!("input_context_preflight_failed:{agent_exec_id}"),
                                    )
                                    .await?;
                                agent_executions::update_completed_tx(
                                    &mut tx,
                                    agent_exec_id,
                                    AgentStatus::Failed,
                                    completed_at,
                                )
                                .await?;
                                agent_execution_runtime_facts::upsert_tx(&mut tx, &runtime_facts)
                                    .await?;
                                if let Some(receipt) = acp::runtime_receipt_from_error(&error) {
                                    let record = runtime_receipt_record_from_receipt(
                                        agent_exec_id,
                                        receipt,
                                        completed_at,
                                    )?;
                                    agent_execution_runtime_receipts::upsert_tx(&mut tx, &record)
                                        .await?;
                                }
                                tx.commit().await?;
                                Ok(())
                            }
                            .await;
                            if let Err(persistence_error) = persistence_result {
                                // Retain the structured input failure so outer DB retry heuristics
                                // cannot turn a diagnostic write failure into another provider attempt.
                                return Err(error.context(format!(
                                    "Failed to persist input context preflight diagnostics: {}",
                                    redact_runtime_message(&format!("{persistence_error:#}")),
                                )));
                            }
                            let _ = self.events.send(
                                domain::events::DomainEvent::RuntimeStatusChanged {
                                    run_id,
                                    stage_id: stage_id.clone(),
                                    agent_id: agent_id.clone(),
                                    provider: provider.clone(),
                                    event_kind: "input_context_preflight_failed".into(),
                                },
                            );
                            return Err(error);
                        }
                        if let Some(claimed) = preclaimed_start.as_ref() {
                            if self
                                .auto_requeue_session_identity_conflict_before_prompt(
                                    &item,
                                    claimed,
                                    policy_decision.as_ref(),
                                    run_id,
                                    &stage_id,
                                    &agent_id,
                                    &provider,
                                    &error,
                                    completed_at,
                                )
                                .await?
                            {
                                return Err(WorkItemRequeued {
                                    work_item_id: item.id.clone(),
                                    reason: "session_identity_conflict_before_prompt",
                                }
                                .into());
                            }
                        }
                        if let Some(claimed) = preclaimed_start.as_ref() {
                            if self
                                .auto_requeue_active_prompt_close(
                                    &item,
                                    claimed,
                                    policy_decision.as_ref(),
                                    run_id,
                                    &stage_id,
                                    &agent_id,
                                    &provider,
                                    &error,
                                    completed_at,
                                    !p088_code_writer_completion_candidate,
                                )
                                .await?
                            {
                                return Err(WorkItemRequeued {
                                    work_item_id: item.id.clone(),
                                    reason: "active_prompt_transport_closed",
                                }
                                .into());
                            }
                        }
                        let runtime_facts =
                            runtime_facts_for_acp_error(agent_exec_id, &error, completed_at);
                        if let Err(update_error) = agent_executions::update_completed(
                            &self.pool,
                            agent_exec_id,
                            AgentStatus::Failed,
                            completed_at,
                        )
                        .await
                        {
                            warn!(
                                run_id = %run_id,
                                stage_id = %stage_id,
                                agent_id = %agent_id,
                                agent_execution_id = %agent_exec_id,
                                error = %update_error,
                                "Failed to mark ACP startup failure execution as failed"
                            );
                        }
                        if let Err(update_error) =
                            agent_execution_runtime_facts::upsert(&self.pool, &runtime_facts).await
                        {
                            warn!(
                                run_id = %run_id,
                                stage_id = %stage_id,
                                agent_id = %agent_id,
                                agent_execution_id = %agent_exec_id,
                                error = %update_error,
                                "Failed to persist ACP startup failure runtime facts"
                            );
                        }
                        crate::shadow_escalation::try_write_shadow_escalation_from_runtime_facts(
                            &self.pool,
                            agent_exec_id,
                            &runtime_facts,
                            completed_at,
                        )
                        .await;
                        if let Some(receipt) = acp::runtime_receipt_from_error(&error) {
                            match runtime_receipt_record_from_receipt(
                                agent_exec_id,
                                receipt,
                                completed_at,
                            ) {
                                Ok(receipt_record) => {
                                    if let Err(update_error) =
                                        agent_execution_runtime_receipts::upsert(
                                            &self.pool,
                                            &receipt_record,
                                        )
                                        .await
                                    {
                                        warn!(
                                            run_id = %run_id,
                                            stage_id = %stage_id,
                                            agent_id = %agent_id,
                                            agent_execution_id = %agent_exec_id,
                                            error = %update_error,
                                            "Failed to persist ACP startup failure runtime receipt"
                                        );
                                    }
                                }
                                Err(update_error) => {
                                    warn!(
                                        run_id = %run_id,
                                        stage_id = %stage_id,
                                        agent_id = %agent_id,
                                        agent_execution_id = %agent_exec_id,
                                        error = %update_error,
                                        "Failed to encode ACP startup failure runtime receipt"
                                    );
                                }
                            }
                        }
                        if p088_code_writer_completion_candidate {
                            let mut p088_error_post_fingerprint_path: Option<String> = None;
                            let p088_error_post_fingerprint = if worktree_write_enabled {
                                match capture_worktree_fingerprint_v1(WorktreeFingerprintInput {
                                    worktree_root: PathBuf::from(&effective_working_directory),
                                    run_id: run_id.to_string(),
                                    stage_execution_id: stage_execution_id
                                        .map(|id| id.to_string())
                                        .unwrap_or_else(|| stage_id.clone()),
                                    agent_execution_id: agent_exec_id.to_string(),
                                    session_generation_id: req
                                        .session_generation_id
                                        .clone()
                                        .unwrap_or_else(|| "none".to_string()),
                                    capture_phase: CapturePhase::PostOriginalPrompt,
                                    active_proposal_id: Some("088".to_string()),
                                    baseline: p088_pre_original_fingerprint.as_ref(),
                                })
                                .await
                                {
                                    Ok(fingerprint) => {
                                        p088_error_post_fingerprint_path =
                                            persist_p088_worktree_fingerprint(
                                                &run.artifact_root,
                                                agent_exec_id,
                                                &fingerprint,
                                            )
                                            .await
                                            .ok();
                                        Some(fingerprint)
                                    }
                                    Err(capture_error) => {
                                        warn!(
                                            run_id = %run_id,
                                            stage_id = %stage_id,
                                            agent_id = %agent_id,
                                            agent_execution_id = %agent_exec_id,
                                            error = %capture_error,
                                            "P088 error-path post-original worktree fingerprint capture failed"
                                        );
                                        None
                                    }
                                }
                            } else {
                                None
                            };
                            let error_settlement = settle_agent_outputs_from_discovery_decisions(
                                &declared_outputs,
                                &expected_outputs,
                                &[],
                                &[],
                            )
                            .ok();
                            let empty_capture = acp::AcpCompletionTextCaptureMetadata::default();
                            if let Some(stage_execution_id) = stage_execution_id {
                                if let Err(persist_error) =
                                    persist_p088_code_writer_completion_receipt(
                                        &self.pool,
                                        &run.artifact_root,
                                        run_id,
                                        stage_execution_id,
                                        &stage_id,
                                        agent_exec_id,
                                        req.session_generation_id.as_deref(),
                                        &provider,
                                        model.as_deref(),
                                        &p088_pre_original_fingerprint,
                                        &p088_error_post_fingerprint,
                                        p088_pre_original_fingerprint_path.as_deref(),
                                        p088_error_post_fingerprint_path.as_deref(),
                                        error_settlement.as_ref(),
                                        None,
                                        &empty_capture,
                                        None,
                                        acp::runtime_receipt_from_error(&error),
                                        None,
                                        None,
                                        None,
                                        None,
                                        false,
                                        0,
                                        p088_operator_retry_completion_recovery,
                                        Some("skipped_no_live_session"),
                                        None,
                                        None,
                                        completed_at,
                                    )
                                    .await
                                {
                                    warn!(
                                        run_id = %run_id,
                                        stage_id = %stage_id,
                                        agent_id = %agent_id,
                                        agent_execution_id = %agent_exec_id,
                                        error = %persist_error,
                                        "Failed to persist P088 error-path completion receipt"
                                    );
                                }
                            }
                        }
                        if let Some(decision) = policy_decision.as_ref() {
                            match invalidate_generation_after_missing_required_outputs(
                                &self.pool,
                                Some(&decision.generation.id),
                                &runtime_facts,
                            )
                            .await
                            {
                                Ok(true) => {
                                    let _ = self.acp.close_session(&decision.generation.id).await;
                                }
                                Ok(false) => {}
                                Err(update_error) => {
                                    warn!(
                                        run_id = %run_id,
                                        stage_id = %stage_id,
                                        agent_id = %agent_id,
                                        agent_execution_id = %agent_exec_id,
                                        error = %update_error,
                                        "Failed to invalidate session after missing required outputs"
                                    );
                                }
                            }
                        }
                        let _ =
                            self.events
                                .send(domain::events::DomainEvent::RuntimeStatusChanged {
                                    run_id,
                                    stage_id: stage_id.clone(),
                                    agent_id: agent_id.clone(),
                                    provider: provider.clone(),
                                    event_kind: "session_failed".to_string(),
                                });
                        return Err(error);
                    }
                };
                match agent_executions::find_by_id(&self.pool, agent_exec_id).await? {
                    Some(current_execution) if current_execution.status == AgentStatus::Running => {
                    }
                    Some(current_execution) => {
                        warn!(
                            run_id = %run_id,
                            stage_id = %stage_id,
                            agent_id = %agent_id,
                            agent_execution_id = %agent_exec_id,
                            current_status = %current_execution.status,
                            "Discarding late ACP result for agent execution that is no longer running"
                        );
                        return Ok(());
                    }
                    None => {
                        warn!(
                            run_id = %run_id,
                            stage_id = %stage_id,
                            agent_id = %agent_id,
                            agent_execution_id = %agent_exec_id,
                            "Discarding late ACP result for missing agent execution"
                        );
                        return Ok(());
                    }
                }

                // Reject a host-fenced result before discovery, repair or artifact writes.
                // Non-host supersession still reaches P082 claim-CAS quarantine.
                // Authoritative settlement rechecks under its own writer transaction below.
                let mut result_ownership_tx = self
                    .begin_executor_transaction(
                        "executor.provider_result_ownership",
                        format!("provider_result_ownership:{agent_exec_id}"),
                    )
                    .await?;
                let host_owns_result = work_items::host_interruption_owns_attempt_tx(
                    &mut result_ownership_tx,
                    agent_exec_id,
                )
                .await?;
                result_ownership_tx.commit().await?;
                if host_owns_result {
                    return Err(WorkItemRequeued {
                        work_item_id: item.id.clone(),
                        reason: "host_interruption_owns_provider_result",
                    }
                    .into());
                }

                // P017 B2-004: Check mediation staleness for mediation-owned executions.
                // If the mediation has been superseded or canceled while the agent ran,
                // record the output as ignored_late_output and skip artifact persistence.
                let mediation_stale = if owner_kind == "lead_conflict_mediation" {
                    if let Some(ref med_id) = mediation_record_id {
                        match db::repos::lead_conflict_mediations::find_by_id(&self.pool, med_id)
                            .await
                        {
                            Ok(Some(med)) => med.status.is_terminal(),
                            Ok(None) => {
                                warn!(
                                    mediation_id = %med_id,
                                    "Mediation record not found; treating output as stale"
                                );
                                true
                            }
                            Err(e) => {
                                // MC-003: Fail closed on DB error — if we can't verify
                                // mediation status, treat output as stale to prevent
                                // persisting against a terminal or superseded mediation.
                                warn!(
                                    mediation_id = %med_id,
                                    error = %e,
                                    "Failed to check mediation staleness; treating as stale (fail-closed)"
                                );
                                true
                            }
                        }
                    } else {
                        false
                    }
                } else {
                    false
                };

                if mediation_stale {
                    info!(
                        run_id = %run_id,
                        agent_id = %agent_id,
                        mediation_record_id = ?mediation_record_id,
                        "Mediation-owned execution output is stale; recording as ignored_late_output"
                    );
                    let completed_at = chrono::Utc::now();
                    let mut facts =
                        AgentExecutionRuntimeFacts::defaults_for(agent_exec_id, completed_at);
                    facts.output_settlement = AgentOutputSettlement::IgnoredLateOutputs;
                    facts.ignored_late_output_count = 1;
                    facts.late_output_count = 1;
                    facts.valid_required_outputs = false;
                    agent_execution_runtime_facts::upsert(&self.pool, &facts).await?;
                    agent_executions::update_completed(
                        &self.pool,
                        agent_exec_id,
                        AgentStatus::Failed,
                        completed_at,
                    )
                    .await?;
                    // OPS-002 (P017 R4): emit mediation_late_output_ignored_total
                    // per ignored late output so dashboards can detect
                    // unexpected provider lag against superseded/canceled
                    // mediations.
                    if let Some(ref med_id) = mediation_record_id {
                        let mut metric_tx = self
                            .begin_executor_transaction(
                                "executor.record_mediation_late_output_ignored",
                                format!("executor.record_mediation_late_output_ignored:{med_id}"),
                            )
                            .await?;
                        let _ =
                            db::repos::workflow_conflicts::record_mediation_late_output_ignored_tx(
                                &mut metric_tx,
                                &run_id.to_string(),
                                None,
                                med_id,
                                "mediation_terminal_or_missing",
                                completed_at,
                            )
                            .await;
                        let _ = metric_tx.commit().await;
                    }
                    projections::rebuild_all_for_run(&self.pool, run_id).await?;
                    return Ok(());
                }

                // P017 B2-004: Check mediation staleness for mediation-owned executions.
                // If the mediation has been superseded or canceled while the agent ran,
                // record the output as ignored_late_output and skip artifact persistence.
                let mediation_stale = if owner_kind == "lead_conflict_mediation" {
                    if let Some(ref med_id) = mediation_record_id {
                        match db::repos::lead_conflict_mediations::find_by_id(&self.pool, med_id)
                            .await
                        {
                            Ok(Some(med)) => med.status.is_terminal(),
                            Ok(None) => {
                                warn!(
                                    mediation_id = %med_id,
                                    "Mediation record not found; treating output as stale"
                                );
                                true
                            }
                            Err(e) => {
                                // MC-003: Fail closed on DB error — if we can't verify
                                // mediation status, treat output as stale to prevent
                                // persisting against a terminal or superseded mediation.
                                warn!(
                                    mediation_id = %med_id,
                                    error = %e,
                                    "Failed to check mediation staleness; treating as stale (fail-closed)"
                                );
                                true
                            }
                        }
                    } else {
                        false
                    }
                } else {
                    false
                };

                if mediation_stale {
                    info!(
                        run_id = %run_id,
                        agent_id = %agent_id,
                        mediation_record_id = ?mediation_record_id,
                        "Mediation-owned execution output is stale; recording as ignored_late_output"
                    );
                    let completed_at = chrono::Utc::now();
                    let mut facts =
                        AgentExecutionRuntimeFacts::defaults_for(agent_exec_id, completed_at);
                    facts.output_settlement = AgentOutputSettlement::IgnoredLateOutputs;
                    facts.ignored_late_output_count = 1;
                    facts.late_output_count = 1;
                    facts.valid_required_outputs = false;
                    agent_execution_runtime_facts::upsert(&self.pool, &facts).await?;
                    agent_executions::update_completed(
                        &self.pool,
                        agent_exec_id,
                        AgentStatus::Failed,
                        completed_at,
                    )
                    .await?;
                    // OPS-002 (P017 R4): emit mediation_late_output_ignored_total
                    // per ignored late output so dashboards can detect
                    // unexpected provider lag against superseded/canceled
                    // mediations.
                    if let Some(ref med_id) = mediation_record_id {
                        let mut metric_tx = self
                            .begin_executor_transaction(
                                "executor.record_mediation_late_output_ignored",
                                format!("executor.record_mediation_late_output_ignored:{med_id}"),
                            )
                            .await?;
                        let _ =
                            db::repos::workflow_conflicts::record_mediation_late_output_ignored_tx(
                                &mut metric_tx,
                                &run_id.to_string(),
                                None,
                                med_id,
                                "mediation_terminal_or_missing",
                                completed_at,
                            )
                            .await;
                        let _ = metric_tx.commit().await;
                    }
                    projections::rebuild_all_for_run(&self.pool, run_id).await?;
                    return Ok(());
                }

                if !requested_mcp_server_ids.is_empty() {
                    let actual_mcp_extensions_json =
                        serde_json::to_string(&result.actual_mcp_extensions)?;
                    let actual_mcp_runtime_ids_json =
                        serde_json::to_string(&result.actual_mcp_runtime_ids)?;
                    let actual_mcp_observation_json = result
                        .mcp_observation
                        .as_ref()
                        .map(serde_json::to_string)
                        .transpose()?;
                    agent_executions::update_mcp_actual(
                        &self.pool,
                        agent_exec_id,
                        Some(&actual_mcp_extensions_json),
                        Some(&actual_mcp_runtime_ids_json),
                        actual_mcp_observation_json.as_deref(),
                        result.mcp_session_startup_latency_ms,
                    )
                    .await?;
                }

                let mut acp_control_plane_manifest_latency_ms: Option<u64> = None;
                let mut acp_git_changed_files_latency_ms: Option<u64> = None;
                let mut acp_git_manifest_status: Option<String> = None;
                let mut changed_files_manifest_status: Option<GitManifestStatus> = None;
                let mut acp_exact_output_acceptance_latency_ms: Option<u64> = None;
                let mut acp_resume_discovery_warning: Option<String> = None;
                let mut p088_post_original_fingerprint_path: Option<String> = None;
                let p088_post_original_fingerprint =
                    if p088_code_writer_completion_candidate && worktree_write_enabled {
                        match capture_worktree_fingerprint_v1(WorktreeFingerprintInput {
                            worktree_root: PathBuf::from(&effective_working_directory),
                            run_id: run_id.to_string(),
                            stage_execution_id: stage_execution_id
                                .map(|id| id.to_string())
                                .unwrap_or_else(|| stage_id.clone()),
                            agent_execution_id: agent_exec_id.to_string(),
                            session_generation_id: result
                                .session_generation_id
                                .clone()
                                .or_else(|| req.session_generation_id.clone())
                                .unwrap_or_else(|| "none".to_string()),
                            capture_phase: CapturePhase::PostOriginalPrompt,
                            active_proposal_id: Some("088".to_string()),
                            baseline: p088_pre_original_fingerprint.as_ref(),
                        })
                        .await
                        {
                            Ok(fingerprint) => {
                                p088_post_original_fingerprint_path =
                                    persist_p088_worktree_fingerprint(
                                        &run.artifact_root,
                                        agent_exec_id,
                                        &fingerprint,
                                    )
                                    .await
                                    .ok();
                                Some(fingerprint)
                            }
                            Err(error) => {
                                warn!(
                                    run_id = %run_id,
                                    stage_id = %stage_id,
                                    agent_id = %agent_id,
                                    agent_execution_id = %agent_exec_id,
                                    error = %error,
                                    "P088 post-original worktree fingerprint capture failed"
                                );
                                None
                            }
                        }
                    } else {
                        None
                    };
                let generated_run_state =
                    generate_declared_run_state_output(&self.pool, &run, &expected_outputs).await;
                let mut declared_output_settlement = if !declared_outputs.is_empty() {
                    let manifest_started = Instant::now();
                    match generate_changed_files_manifest_if_declared(
                        &declared_outputs,
                        Some(effective_working_directory.as_str()),
                        worktree_write_enabled,
                    )
                    .await
                    {
                        Ok(status) => {
                            changed_files_manifest_status = status.clone();
                            acp_git_manifest_status = status.map(|status| {
                                serde_json::to_value(status)
                                    .ok()
                                    .and_then(|value| value.as_str().map(str::to_string))
                                    .unwrap_or_else(|| "unknown".to_string())
                            });
                        }
                        Err(error) => {
                            changed_files_manifest_status = Some(GitManifestStatus::CommandFailed);
                            acp_git_manifest_status = Some("command_failed".to_string());
                            acp_resume_discovery_warning =
                                Some("git_manifest_generation_failed".to_string());
                            error!(
                                run_id = %run_id,
                                stage_id = %stage_id,
                                agent_id = %agent_id,
                                error = %error,
                                "Failed to generate changed-files manifest"
                            );
                        }
                    }
                    let manifest_latency_ms = manifest_started.elapsed().as_millis() as u64;
                    acp_control_plane_manifest_latency_ms = Some(manifest_latency_ms);
                    acp_git_changed_files_latency_ms = Some(manifest_latency_ms);
                    info!(
                        run_id = %run_id,
                        stage_id = %stage_id,
                        agent_id = %agent_id,
                        acp_control_plane_manifest_latency_ms = manifest_latency_ms,
                        acp_git_changed_files_latency_ms = manifest_latency_ms,
                        acp_git_manifest_status = acp_git_manifest_status.as_deref().unwrap_or("unknown"),
                        "P053 control-plane manifest generation measured"
                    );
                    let exact_output_acceptance_started = Instant::now();
                    let settlement =
                        build_declared_output_discovery_settlement_with_generated_run_state(
                            &expected_outputs,
                            &result.discovered_artifacts,
                            &result.pre_prompt_expected_outputs,
                            &StdDiscoveryFilesystem,
                            generated_run_state.as_ref(),
                        );
                    let found_count = settlement
                        .decisions
                        .iter()
                        .filter(|decision| decision.status == OutputDiscoveryStatus::Accepted)
                        .count();
                    let missing_count = settlement
                        .decisions
                        .iter()
                        .filter(|decision| decision.status == OutputDiscoveryStatus::Missing)
                        .count();
                    let stale_count = settlement
                        .decisions
                        .iter()
                        .filter(|decision| {
                            decision.reason == OutputDiscoveryReason::StaleExpectedOutput
                        })
                        .count();
                    let rejected_count = settlement
                        .decisions
                        .iter()
                        .filter(|decision| decision.status == OutputDiscoveryStatus::Rejected)
                        .count();
                    let exact_output_acceptance_latency_ms =
                        exact_output_acceptance_started.elapsed().as_millis() as u64;
                    acp_exact_output_acceptance_latency_ms =
                        Some(exact_output_acceptance_latency_ms);
                    info!(
                        run_id = %run_id,
                        stage_id = %stage_id,
                        agent_id = %agent_id,
                        acp_exact_output_acceptance_latency_ms = exact_output_acceptance_latency_ms,
                        acp_expected_outputs_found_count = found_count,
                        acp_expected_outputs_missing_count = missing_count,
                        acp_expected_outputs_stale_count = stale_count,
                        acp_expected_outputs_rejected_count = rejected_count,
                        acp_exact_output_aggregate_bytes = settlement.accepted_aggregate_bytes,
                        acp_exact_output_aggregate_cap_hit = settlement.aggregate_cap_hit,
                        acp_reconciliation_pending = false,
                        "P053 exact-output acceptance measured"
                    );
                    if let Some(idempotency_key) = settlement.idempotency_key.as_deref() {
                        debug!(
                            run_id = %run_id,
                            stage_id = %stage_id,
                            agent_id = %agent_id,
                            discovery_settlement_idempotency_key = %idempotency_key,
                            "P053 discovery settlement completed"
                        );
                    }
                    Some(settlement)
                } else {
                    None
                };

                let mut output_contract_repair_turn_count = 0_i64;
                let mut p079_repair_succeeded = false;
                // SEC-P079-SETTLEMENT-002: hoisted to outer scope so the post-import terminal
                // settle block (outside the nested repair block) can access them.
                let mut p079_repair_attempt_id_outer: Option<String> = None;
                let mut p079_repair_lease_key_outer: Option<String> = None;
                let mut p079_repair_lease_inserted_outer = false;
                let mut p079_repair_materialized_outer = false;
                let mut p079_recovered_final_settlement_outer = "valid_outputs_from_repair";
                let mut p088_completion_turn_attempted = false;
                let mut p088_completion_turn_result: Option<String> = None;
                let mut p088_completion_repair_text_capture: Option<
                    acp::AcpCompletionTextCaptureMetadata,
                > = None;
                let mut p088_completion_repair_runtime_receipt: Option<acp::AcpRuntimeReceipt> =
                    None;
                let mut p088_completion_repair_runtime_prompt_receipt: Option<
                    AgentExecutionRuntimePromptReceiptRecord,
                > = None;
                let mut p090_staged_repair_materialization: Option<
                    P090StagedRepairMaterialization,
                > = None;
                if let Some(settlement) = declared_output_settlement.as_ref() {
                    let captured = build_captured_outputs_from_discovery_decisions(
                        &declared_outputs,
                        &settlement.decisions,
                        &settlement.accepted_payloads,
                    );
                    let mut validation = self
                        .validate_task_outputs_with_conflict_resolution_context(
                            run_id, &stage_id, &agent_id, &captured,
                        )
                        .await?;
                    enforce_generated_run_state_status(&mut validation, settlement);
                    if validation_summary_requires_output_contract_repair(&validation)
                        && !generated_run_state_failed(settlement)
                    {
                        if let Some(skip_classification) =
                            output_contract_repair_skip_classification(
                                &result.status,
                                result.transcript_text.as_deref(),
                                result.runtime_receipt.as_ref(),
                            )
                        {
                            warn!(
                                run_id = %run_id,
                                stage_id = %stage_id,
                                agent_id = %agent_id,
                                agent_execution_id = %agent_exec_id,
                                failure_kind = %skip_classification.failure_kind,
                                "Output contract repair skipped because provider failed before producing assistant output"
                            );
                            self.record_output_contract_repair_event(
                                policy_decision.as_ref(),
                                domain::session::SessionEventType::OutputContractRepairSkipped,
                                serde_json::json!({
                                    "agent_execution_id": agent_exec_id.to_string(),
                                    "stage_execution_id": stage_execution_id.map(|id| id.to_string()),
                                    "failure_kind": skip_classification.failure_kind.to_string(),
                                    "operator_action_hint": skip_classification.operator_action_hint.to_string(),
                                    "retry_after": skip_classification.retry_after.map(|dt| dt.to_rfc3339()),
                                    "reason": "provider_failed_before_assistant_output",
                                }),
                                run_id,
                                &stage_id,
                                &agent_id,
                            )
                            .await;
                        } else {
                            let p088_work_change_kind = p088_post_original_fingerprint
                                .as_ref()
                                .map(|fingerprint| fingerprint.summary.work_change_kind);
                            let p088_completion_eligible = p088_code_writer_completion_candidate
                                && (matches!(
                                    p088_work_change_kind,
                                    Some(WorkChangeKind::CurrentAttemptDiff)
                                ) || p088_operator_retry_completion_recovery);
                            if let Some(session_generation_id) =
                                result.session_generation_id.clone().or_else(|| {
                                    policy_decision
                                        .as_ref()
                                        .map(|decision| decision.generation.id.clone())
                                })
                            {
                                let failed_generic_repair_count =
                                sessions::count_generation_events_for_agent_execution(
                                    &self.pool,
                                    &session_generation_id,
                                    domain::session::SessionEventType::OutputContractRepairFailed,
                                    &agent_exec_id.to_string(),
                                )
                                .await
                                .unwrap_or(0);
                                let generic_repair_already_failed =
                                    p088_should_block_after_generic_repair_failed(
                                        p088_code_writer_completion_candidate,
                                        p088_completion_eligible,
                                        failed_generic_repair_count,
                                    );
                                if generic_repair_already_failed {
                                    p088_completion_turn_result = Some(
                                    "generic_repair_already_failed_completion_contract_required"
                                        .to_string(),
                                );
                                    warn!(
                                        run_id = %run_id,
                                        stage_id = %stage_id,
                                        agent_id = %agent_id,
                                        agent_execution_id = %agent_exec_id,
                                        session_generation_id = %session_generation_id,
                                        "P088 blocked ineligible code_writer completion attempt after failed generic repair"
                                    );
                                    self.record_output_contract_repair_event(
                                    policy_decision.as_ref(),
                                    domain::session::SessionEventType::OutputContractRepairSkipped,
                                    serde_json::json!({
                                        "agent_execution_id": agent_exec_id.to_string(),
                                        "stage_execution_id": stage_execution_id.map(|id| id.to_string()),
                                        "failure_kind": "generic_repair_already_failed_completion_contract_required",
                                    }),
                                    run_id,
                                    &stage_id,
                                    &agent_id,
                                )
                                .await;
                                    self.record_code_writer_completion_event(
                                    policy_decision.as_ref(),
                                    domain::session::SessionEventType::CodeWriterCompletionFailed,
                                    serde_json::json!({
                                        "agent_execution_id": agent_exec_id.to_string(),
                                        "stage_execution_id": stage_execution_id.map(|id| id.to_string()),
                                        "repair_turn_count": 0,
                                        "result": "generic_repair_already_failed_completion_contract_required",
                                    }),
                                    run_id,
                                    &stage_id,
                                    &agent_id,
                                )
                                .await;
                                } else {
                                    // P079 MISSING-006 eligibility gates — skip the repair lane if the
                                    // run is in an ineligible state. Covers cancellation, approval-pending,
                                    // and active workflow conflict as required by the approved proposal.
                                    let p079_run_state_opt =
                                        db::repos::runs::find_by_id(&self.pool, run_id)
                                            .await
                                            .ok()
                                            .flatten();
                                    let p079_run_is_cancelling = p079_run_state_opt
                                        .as_ref()
                                        .map(|r| {
                                            matches!(
                                                r.status,
                                                domain::run::RunStatus::Cancelling
                                                    | domain::run::RunStatus::Cancelled
                                            )
                                        })
                                        .unwrap_or(false);
                                    // P079 gate: approval-pending — do not initiate repair while an
                                    // operator approval is outstanding; the run may transition before
                                    // repair completes, leaving a dangling in-progress lease.
                                    let p079_run_is_waiting_approval = p079_run_state_opt
                                        .as_ref()
                                        .map(|r| {
                                            matches!(
                                                r.status,
                                                domain::run::RunStatus::WaitingApproval
                                            )
                                        })
                                        .unwrap_or(false);
                                    // P079 gate: active workflow conflict — do not initiate repair
                                    // while a blocking conflict is unresolved. Repair outputs could be
                                    // invalidated by the pending conflict resolution decision.
                                    let p079_has_blocking_conflict =
                                        db::repos::workflow_conflicts::get_current_blocking_conflict(
                                            &self.pool, run_id,
                                        )
                                        .await
                                        .ok()
                                        .flatten()
                                        .is_some();
                                    // Combined ineligibility flag threaded into the dispatch block.
                                    let p079_run_is_cancelling = p079_run_is_cancelling
                                        || p079_run_is_waiting_approval
                                        || p079_has_blocking_conflict;

                                    // P079 recovery step: parse current-invocation transcript output
                                    // with the ACP envelope parser, then route candidates through the
                                    // same settlement and validation path as normal provider output.
                                    let mut p079_transcript_recovery_obj =
                                        p079_attempt_transcript_recovery_with_generated_run_state(
                                            result.transcript_text.as_deref(),
                                            &expected_outputs,
                                            &result.pre_prompt_expected_outputs,
                                            generated_run_state.as_ref(),
                                        );
                                    let mut p079_transcript_recovery_settlement: Option<
                                        DeclaredOutputDiscoverySettlement,
                                    > = None;
                                    let mut p079_transcript_recovery_validation: Option<
                                        TaskValidationSummary,
                                    > = None;
                                    if let Some(transcript_settlement) =
                                        p079_transcript_recovery_obj.settlement.clone()
                                    {
                                        let merged_transcript_settlement =
                                            declared_output_settlement
                                                .as_ref()
                                                .map(|original_settlement| {
                                                    merge_repair_discovery_settlements(
                                                        original_settlement,
                                                        &transcript_settlement,
                                                    )
                                                })
                                                .unwrap_or_else(|| transcript_settlement.clone());
                                        let transcript_captured =
                                            build_captured_outputs_from_discovery_decisions(
                                                &declared_outputs,
                                                &merged_transcript_settlement.decisions,
                                                &merged_transcript_settlement.accepted_payloads,
                                            );
                                        let transcript_validation = self
                                            .validate_task_outputs_with_conflict_resolution_context(
                                                run_id,
                                                &stage_id,
                                                &agent_id,
                                                &transcript_captured,
                                            )
                                            .await?;
                                        if transcript_validation.failure_class.is_none() {
                                            p079_transcript_recovery_obj.evidence.result =
                                                domain::output_contract_repair::TranscriptRecoveryResult::Accepted;
                                            p079_transcript_recovery_obj.evidence.result_subtype =
                                                None;
                                            p079_transcript_recovery_obj.evidence.recovery_source =
                                                Some(domain::output_contract_repair::RecoverySource::Transcript);
                                            p079_transcript_recovery_settlement =
                                                Some(merged_transcript_settlement);
                                            p079_transcript_recovery_validation =
                                                Some(transcript_validation);
                                        } else {
                                            p079_transcript_recovery_obj.evidence.result =
                                                domain::output_contract_repair::TranscriptRecoveryResult::RejectedInvalid;
                                            p079_transcript_recovery_obj.evidence.result_subtype =
                                                transcript_validation.failure_class.as_ref().map(
                                                    |failure| match failure {
                                                        domain::validation::ValidationFailureClass::NoOutputProduced => {
                                                            "no_output_produced"
                                                        }
                                                        domain::validation::ValidationFailureClass::EmptyOutput => {
                                                            "empty_output"
                                                        }
                                                        domain::validation::ValidationFailureClass::MissingRequiredOutputs => {
                                                            "missing_required_outputs"
                                                        }
                                                        domain::validation::ValidationFailureClass::InvalidRequiredOutputs => {
                                                            "invalid_required_outputs"
                                                        }
                                                        domain::validation::ValidationFailureClass::ProviderModeMismatch => {
                                                            "provider_mode_mismatch"
                                                        }
                                                        domain::validation::ValidationFailureClass::OutputContractMismatch => {
                                                            "output_contract_mismatch"
                                                        }
                                                        domain::validation::ValidationFailureClass::PersistenceFailure => {
                                                            "persistence_failure"
                                                        }
                                                    }
                                                    .to_string(),
                                                );
                                            p079_transcript_recovery_obj.evidence.recovery_source =
                                                Some(domain::output_contract_repair::RecoverySource::Transcript);
                                        }
                                    }
                                    let p079_transcript_recovery_succeeded = matches!(
                                        p079_transcript_recovery_obj.evidence.result,
                                        domain::output_contract_repair::TranscriptRecoveryResult::Accepted
                                    );
                                    let p079_transcript_recovery_json_str = serde_json::to_string(
                                        &p079_transcript_recovery_obj.evidence,
                                    )
                                    .ok();

                                    // P079: repair_attempt_id is threaded out of the insert block so
                                    // update functions can record the final outcome after the repair turn.
                                    // P079-SEC-HIGH-003: repair is fail-closed — if the evidence row
                                    // cannot be durably committed, the ACP repair turn is blocked.
                                    // REL-r2-1: lease_key and lease_inserted track durable ordering state.
                                    let mut p079_repair_attempt_id: Option<String> = None;
                                    let mut p079_repair_lease_key: Option<String> = None;
                                    let mut p079_repair_lease_inserted = false;
                                    // SEC-P079-SETTLEMENT-002: capture materialized flag at outer scope
                                    // so the terminal "recovered" settle can be deferred until AFTER
                                    // import_declared_contract_outputs commits the CAS. Without this
                                    // deferral, P079 evidence can be marked recovered while the CAS
                                    // rejects outputs as ignored_late.
                                    // SEC-P079-001: set inside the inner block once provider_family
                                    // is known. The block unconditionally assigns this before any
                                    // conditional paths, so no initializer is needed here.
                                    let p079_permission_enforcement_advisory;
                                    {
                                        let initial_failure_class = match &validation.failure_class {
                                            Some(domain::validation::ValidationFailureClass::NoOutputProduced) => "no_output_produced",
                                            Some(domain::validation::ValidationFailureClass::EmptyOutput) => "empty_output",
                                            Some(domain::validation::ValidationFailureClass::MissingRequiredOutputs) => "missing_required_outputs",
                                            Some(domain::validation::ValidationFailureClass::InvalidRequiredOutputs) => "invalid_required_outputs",
                                            Some(domain::validation::ValidationFailureClass::ProviderModeMismatch) => "provider_mode_mismatch",
                                            _ => "output_contract_mismatch",
                                        };
                                        let provider_lower = provider.to_lowercase();
                                        // SEC-P079-MED-006: track whether the provider string is a
                                        // recognized canonical value. Unknown provider names must not
                                        // inherit the fixture/enforced posture; they are forced
                                        // advisory-only (fail-closed) below.
                                        let p079_unknown_provider = !matches!(
                                            provider_lower.as_str(),
                                            "claude"
                                                | "claude-code"
                                                | "anthropic"
                                                | "codex"
                                                | "openai"
                                                | "gemini"
                                                | "google"
                                                | "junie"
                                                | "auggie"
                                                | "fixture"
                                                | "test"
                                                | "mock"
                                        );
                                        let provider_family = match provider_lower.as_str() {
                                            "claude" | "claude-code" | "anthropic" => "claude",
                                            "codex" | "openai" => "codex",
                                            "gemini" | "google" => "gemini",
                                            "junie" => "junie",
                                            "auggie" => "auggie",
                                            // Unknown providers: DB requires a valid CHECK value,
                                            // but advisory posture is forced below so repair
                                            // dispatch never proceeds.
                                            _ => "fixture",
                                        };
                                        // SEC-P079-001: record whether this provider's session runs in
                                        // enforcement-capable mode. All current providers (codex, claude,
                                        // gemini, junie, auggie) use full-access/bypassPermissions, so
                                        // permission enforcement is advisory only — the transport posture
                                        // intercepts only voluntary permission requests.
                                        // SEC-P079-MED-006: unknown providers are also forced advisory
                                        // (fail-closed) to prevent bypass via unrecognized provider aliases.
                                        // Assigned to the outer variable so the dispatch gate can read it.
                                        p079_permission_enforcement_advisory = p079_unknown_provider
                                            || !p079_provider_supports_enforced_permissions(
                                                provider_family,
                                            );
                                        let now_ts = chrono::Utc::now().to_rfc3339();
                                        let required_outputs_json = serde_json::to_string(
                                            &declared_outputs.iter().map(|o| serde_json::json!({
                                                "name": o.output_name,
                                                "contract_id": o.schema.as_ref().map(|s| s.contract_id.as_str()).unwrap_or(""),
                                                "canonical_path": o.target_path,
                                            })).collect::<Vec<_>>()
                                        ).unwrap_or_else(|_| "[]".to_string());
                                        let required_output_mode = declared_outputs
                                            .first()
                                            .and_then(|o| o.schema.as_ref())
                                            .and_then(|s| s.validation_mode.as_deref())
                                            .unwrap_or("strict_structured")
                                            .to_string();
                                        let p079_new_attempt_id = uuid::Uuid::new_v4().to_string();
                                        // REL-r2-1: pre-compute deterministic lease key so it can be
                                        // persisted in both the event row and the lease row atomically.
                                        // The key includes frozen_fallback_policy_hash (empty string for repair
                                        // leases; actual hash for fallback leases) to satisfy the single-flight
                                        // contract from the approved proposal (REL-r2-10).
                                        let p079_computed_lease_key = {
                                            let stage_exe_str = stage_execution_id
                                                .map(|id| id.to_string())
                                                .unwrap_or_else(|| stage_id.to_string());
                                            // Repair lease: policy hash component is empty string.
                                            // Fallback leases (when implemented) must supply the actual frozen hash.
                                            let frozen_policy_hash = "";
                                            let raw = format!(
                                                "{}:{}:{}:output_contract_repair.v1:{}",
                                                run_id,
                                                stage_exe_str,
                                                agent_exec_id,
                                                frozen_policy_hash
                                            );
                                            format!("{:x}", Sha256::digest(raw.as_bytes()))
                                        };
                                        let p079_lease_idempotency =
                                            uuid::Uuid::new_v4().to_string();
                                        let p079_event = domain::output_contract_repair::OutputContractRepairEventRow {
                                            repair_attempt_id: p079_new_attempt_id.clone(),
                                            schema_version: domain::output_contract_repair::OutputContractRepairEvidence::SCHEMA_VERSION.to_string(),
                                            run_id: run_id.to_string(),
                                            stage_execution_id: stage_execution_id.map(|id| id.to_string()).unwrap_or_else(|| stage_id.to_string()),
                                            agent_execution_id: agent_exec_id.to_string(),
                                            session_generation_id: session_generation_id.clone(),
                                            role: agent_id.to_string(),
                                            provider_family: provider_family.to_string(),
                                            adapter_family: provider_family.to_string(),
                                            required_output_mode,
                                            initial_failure_class: initial_failure_class.to_string(),
                                            initial_failure_subtype: None,
                                            status: "in_progress".to_string(),
                                            presentation_category: "informational".to_string(),
                                            recommended_next_action: "continue".to_string(),
                                            final_output_settlement: None,
                                            same_session_repair_json: None,
                                            // MISSING-001/002: persist transcript recovery result
                                            // (bounds-checked, ordering-establishing) in the event row.
                                            transcript_recovery_json: p079_transcript_recovery_json_str.clone(),
                                            provider_fallback_json: None,
                                            provider_plan_evidence_json: None,
                                            required_outputs_json,
                                            permission_decisions_json: "[]".to_string(),
                                            repair_budget_consumed: false,
                                            fallback_budget_consumed: false,
                                            repair_prompt_template_version: Some(domain::output_contract_repair::OutputContractRepairEvidence::REPAIR_PROMPT_TEMPLATE_VERSION.to_string()),
                                            recovery_parser_version: Some(domain::output_contract_repair::OutputContractRepairEvidence::RECOVERY_PARSER_VERSION.to_string()),
                                            // Output repair is always-on core settlement behavior. Keep
                                            // policy_feature_flags empty unless a future frozen YAML policy
                                            // contributes explicit feature flags.
                                            policy_feature_flags_json: "[]".to_string(),
                                            evidence_artifact_path: None,
                                            lease_id: Some(p079_computed_lease_key.clone()),
                                            evidence_version: 1,
                                            projection_integrity: "fresh".to_string(),
                                            projection_stale_since: None,
                                            projection_schema_version: "output_contract_repair_events_v1".to_string(),
                                            projection_rebuild_attempts: 0,
                                            recorded_at: now_ts.clone(),
                                            created_at: now_ts.clone(),
                                            updated_at: now_ts,
                                        };
                                        // REL-r2-1: pre-build lease row before the atomic
                                        // insert so a crash between the two writes is impossible.
                                        let p079_lease_now = chrono::Utc::now();
                                        let p079_lease_expires = p079_lease_now
                                            + chrono::Duration::seconds(domain::output_contract_repair::DEFAULT_REPAIR_LEASE_SECONDS);
                                        let p079_lease_row = domain::output_contract_repair::OutputContractRepairLeaseRow {
                                            lease_key: p079_computed_lease_key.clone(),
                                            schema_version: "output_contract_repair_leases_v1".to_string(),
                                            repair_event_id: p079_new_attempt_id.clone(),
                                            run_id: run_id.to_string(),
                                            stage_execution_id: stage_execution_id
                                                .map(|id| id.to_string())
                                                .unwrap_or_else(|| stage_id.to_string()),
                                            parent_agent_execution_id: agent_exec_id.to_string(),
                                            lease_kind: domain::output_contract_repair::LeaseKind::Repair,
                                            lease_state: domain::output_contract_repair::LeaseState::Reserved,
                                            settled_result: None,
                                            reclamation_reason: None,
                                            frozen_fallback_policy_hash: None,
                                            idempotency_token: p079_lease_idempotency.clone(),
                                            // SEC-HIGH-003: bind to the authenticated
                                            // caller_principal_id from the work-item payload
                                            // (set by external API callers via P029). When
                                            // the repair is triggered internally by the engine
                                            // orchestrator (no caller in the payload), use the
                                            // named system principal rather than unknown_principal
                                            // so the lease is always traceable and never
                                            // ambiguous in the audit trail. Do NOT fall back
                                            // to unknown_principal.
                                            lease_owner_principal_id: payload["caller_principal_id"]
                                                .as_str()
                                                .filter(|s| !s.trim().is_empty())
                                                .unwrap_or(domain::output_contract_repair::ENGINE_REPAIR_SYSTEM_PRINCIPAL)
                                                .to_string(),
                                            lease_acquired_at: p079_lease_now.to_rfc3339(),
                                            lease_expires_at: p079_lease_expires.to_rfc3339(),
                                            lease_seconds: domain::output_contract_repair::DEFAULT_REPAIR_LEASE_SECONDS,
                                            dispatch_committed_at: None,
                                            version: 0,
                                            infra_retry_count: 0,
                                            created_at: p079_lease_now.to_rfc3339(),
                                            updated_at: p079_lease_now.to_rfc3339(),
                                        };
                                        // Atomic: event + reserved lease in one SQLite transaction.
                                        // On failure neither row is committed, no orphan cleanup needed.
                                        match ocr_repo::insert_repair_event_and_lease(
                                            &self.pool,
                                            &p079_event,
                                            &p079_lease_row,
                                        )
                                        .await
                                        {
                                            Ok(()) => {
                                                p079_repair_attempt_id =
                                                    Some(p079_new_attempt_id.clone());
                                                p079_repair_lease_key =
                                                    Some(p079_computed_lease_key.clone());
                                                p079_repair_lease_inserted = true;
                                            }
                                            Err(insert_err) => {
                                                // P079-SEC-HIGH-003: fail closed — do not dispatch repair turn
                                                // without durable evidence + lease rows.
                                                error!(
                                                    run_id = %run_id,
                                                    stage_id = %stage_id,
                                                    agent_execution_id = %agent_exec_id,
                                                    error = %insert_err,
                                                    "P079 repair event+lease atomic insert failed; repair blocked (fail-closed)"
                                                );
                                            }
                                        }
                                    }
                                    // P079-SEC-HIGH-002: only proceed if both the evidence row and
                                    // the repair lease are durably committed (fail-closed).
                                    if p079_repair_attempt_id.is_none()
                                        || !p079_repair_lease_inserted
                                    {
                                        error!(
                                            run_id = %run_id,
                                            stage_id = %stage_id,
                                            agent_execution_id = %agent_exec_id,
                                            lease_inserted = p079_repair_lease_inserted,
                                            "P079 repair dispatch blocked: evidence row or lease not committed (fail-closed)"
                                        );
                                    } else {
                                        let mut repair_req = req.clone();
                                        // P079 SEC-003: create a 0700 protected directory for
                                        // plan-evidence isolation and collect any provider plan files.
                                        if let (Some(ref meta_root), Some(ref attempt_id)) = (
                                            req.chainworks_meta_root.as_ref(),
                                            p079_repair_attempt_id.as_ref(),
                                        ) {
                                            // Resolve relative meta-root against run.workspace_root
                                            // so plan-evidence files land inside the canonical run
                                            // boundary regardless of daemon working directory.
                                            let meta_root_abs = p079_resolve_meta_root_abs(
                                                meta_root.as_str(),
                                                &req.workspace_root,
                                            );
                                            // P079 approved contract: directory uses agent_execution_id.
                                            let plan_ev_dir = meta_root_abs
                                                .join("output_contract_repair")
                                                .join(agent_exec_id.to_string())
                                                .join("plan_evidence");
                                            // Defense-in-depth: assert plan_ev_dir is inside meta_root_abs
                                            // before any filesystem operation (path traversal guard).
                                            let plan_ev_in_boundary =
                                                plan_ev_dir.starts_with(&meta_root_abs);
                                            if !plan_ev_in_boundary {
                                                warn!(
                                                    run_id = %run_id,
                                                    plan_ev_dir = %plan_ev_dir.display(),
                                                    meta_root = %meta_root_abs.display(),
                                                    "P079: plan_evidence dir escaped meta_root boundary; \
                                                     skipping directory creation (sec-p079-boundary)"
                                                );
                                            }
                                            // SEC-P079-MED-001: create and permission the
                                            // plan_evidence directory via dirfd/fchmod to
                                            // eliminate the path-based chmod TOCTOU window.
                                            #[cfg(unix)]
                                            let dir_ok = match sec001_mkdirall_dirfd_unix(
                                                &plan_ev_dir,
                                            ) {
                                                Err(e) => {
                                                    warn!(
                                                        run_id = %run_id,
                                                        repair_attempt_id = %attempt_id,
                                                        path = %plan_ev_dir.display(),
                                                        error = %e,
                                                        "P079: failed to create plan_evidence directory (non-fatal)"
                                                    );
                                                    false
                                                }
                                                Ok(dir_fd) => {
                                                    use std::os::unix::io::AsRawFd;
                                                    // fchmod on the open fd; no path-based
                                                    // operation after the dirfd walk.
                                                    if unsafe {
                                                        libc::fchmod(dir_fd.as_raw_fd(), 0o700)
                                                    } < 0
                                                    {
                                                        warn!(
                                                            run_id = %run_id,
                                                            path = %plan_ev_dir.display(),
                                                            error = %std::io::Error::last_os_error(),
                                                            "P079: fchmod 0700 on plan_evidence directory failed"
                                                        );
                                                    }
                                                    true
                                                }
                                            };
                                            #[cfg(not(unix))]
                                            let dir_ok = match std::fs::create_dir_all(&plan_ev_dir)
                                            {
                                                Err(e) => {
                                                    warn!(
                                                        run_id = %run_id,
                                                        repair_attempt_id = %attempt_id,
                                                        path = %plan_ev_dir.display(),
                                                        error = %e,
                                                        "P079: failed to create plan_evidence directory (non-fatal)"
                                                    );
                                                    false
                                                }
                                                Ok(()) => true,
                                            };
                                            // P079 MISSING-004 (now implemented): collect plan evidence
                                            // files from provider-specific locations, redact, and store.
                                            if dir_ok && plan_ev_in_boundary {
                                                let provider_fam = {
                                                    let pl = provider.to_lowercase();
                                                    match pl.as_str() {
                                                        "junie" => "junie",
                                                        _ => "unknown",
                                                    }
                                                };
                                                let p079_plan_evidence = p079_collect_plan_evidence(
                                                    provider_fam,
                                                    &run.workspace_root,
                                                    &meta_root_abs,
                                                    &plan_ev_dir,
                                                    &agent_exec_id.to_string(),
                                                );
                                                if let Some(ref ev) = p079_plan_evidence {
                                                    info!(
                                                        run_id = %run_id,
                                                        stage_id = %stage_id,
                                                        paths = ?ev.paths,
                                                        redactions = ?ev.redactions_applied,
                                                        "P079: plan evidence collected"
                                                    );
                                                    // Persist plan evidence to DB row.
                                                    if let Some(ref pe) = p079_plan_evidence {
                                                        if let Ok(pe_json) =
                                                            serde_json::to_string(pe)
                                                        {
                                                            let pe_ts =
                                                                chrono::Utc::now().to_rfc3339();
                                                            if let Err(e) =
                                                                ocr_repo::update_plan_evidence(
                                                                    &self.pool, attempt_id,
                                                                    &pe_json, &pe_ts,
                                                                )
                                                                .await
                                                            {
                                                                warn!(
                                                                    run_id = %run_id,
                                                                    repair_attempt_id = %attempt_id,
                                                                    error = %e,
                                                                    "P079: failed to persist plan evidence to DB (non-fatal)"
                                                                );
                                                            }
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                        repair_req.prompt = if p088_completion_eligible {
                                            code_writer_completion_repair_prompt(
                                                &validation,
                                                &declared_outputs,
                                            )
                                        } else {
                                            output_contract_repair_prompt(
                                                &validation,
                                                &declared_outputs,
                                                &run_id.to_string(),
                                                &stage_execution_id
                                                    .map(|id| id.to_string())
                                                    .unwrap_or_else(|| stage_id.to_string()),
                                                &agent_exec_id.to_string(),
                                            )
                                        };
                                        repair_req.reuse_existing_session = true;
                                        repair_req.keep_session_alive = true;
                                        repair_req.session_generation_id =
                                            Some(session_generation_id.clone());
                                        repair_req.provider_session_id = result
                                            .provider_session_id
                                            .clone()
                                            .or_else(|| repair_req.provider_session_id.clone());
                                        // P079-SEC-HIGH-001: set repair permission posture so transport
                                        // only grants fs.write to the failed output canonical paths.
                                        let p079_failed_canonical_paths: Vec<String> = declared_outputs
                                        .iter()
                                        .filter(|o| {
                                            validation.output_results.iter().any(|r| {
                                                r.output_name == o.output_name
                                                    && r.status
                                                        != domain::validation::ValidationStatus::Passed
                                            })
                                        })
                                        .map(|o| o.target_path.clone())
                                        .collect();
                                        repair_req.p079_repair_canonical_paths =
                                            Some(p079_failed_canonical_paths);
                                        let repair_prompt_text = repair_req.prompt.clone();
                                        let repair_prompt_bytes = repair_req.prompt.len();
                                        let failed_outputs =
                                            failed_output_validation_details(&validation);
                                        let p088_repair_prompt_artifact_path =
                                            if p088_completion_eligible {
                                                persist_p088_prompt_artifact(
                                                    &run.artifact_root,
                                                    agent_exec_id,
                                                    "code_writer_completion_repair",
                                                    1,
                                                    &repair_prompt_text,
                                                )
                                                .await
                                                .ok()
                                            } else {
                                                None
                                            };
                                        let p088_expected_output_snapshot =
                                            if p088_completion_eligible {
                                                persist_p088_expected_output_snapshot(
                                                    &run.artifact_root,
                                                    agent_exec_id,
                                                    "code_writer_completion_repair",
                                                    1,
                                                    &declared_outputs,
                                                )
                                                .await
                                                .ok()
                                            } else {
                                                None
                                            };
                                        if p088_completion_eligible {
                                            p088_completion_turn_attempted = true;
                                        }
                                        info!(
                                            run_id = %run_id,
                                            stage_id = %stage_id,
                                            agent_id = %agent_id,
                                            agent_execution_id = %agent_exec_id,
                                            session_generation_id = %session_generation_id,
                                            failed_output_count = failed_outputs.len(),
                                            repair_prompt_bytes,
                                            "Output contract repair turn starting"
                                        );
                                        self.record_output_contract_repair_event(
                                policy_decision.as_ref(),
                                domain::session::SessionEventType::OutputContractRepairStarted,
                                serde_json::json!({
                                    "agent_execution_id": agent_exec_id.to_string(),
                                    "stage_execution_id": stage_execution_id.map(|id| id.to_string()),
                                    "failed_outputs": failed_outputs,
                                    "repair_prompt_bytes": repair_prompt_bytes,
                                }),
                                run_id,
                                &stage_id,
                                &agent_id,
                            )
                            .await;
                                        if p088_completion_eligible {
                                            self.record_code_writer_completion_event(
                                    policy_decision.as_ref(),
                                    domain::session::SessionEventType::CodeWriterCompletionStarted,
                                    serde_json::json!({
                                        "agent_execution_id": agent_exec_id.to_string(),
                                        "stage_execution_id": stage_execution_id.map(|id| id.to_string()),
                                        "repair_turn_count": 1,
                                        "repair_prompt_bytes": repair_prompt_bytes,
                                    }),
                                    run_id,
                                    &stage_id,
                                    &agent_id,
                                )
                                .await;
                                        }

                                        let p088_pre_completion_repair_fingerprint =
                                            if p088_completion_eligible && worktree_write_enabled {
                                                match capture_worktree_fingerprint_v1(
                                                    WorktreeFingerprintInput {
                                                        worktree_root: PathBuf::from(
                                                            &effective_working_directory,
                                                        ),
                                                        run_id: run_id.to_string(),
                                                        stage_execution_id: stage_execution_id
                                                            .map(|id| id.to_string())
                                                            .unwrap_or_else(|| stage_id.clone()),
                                                        agent_execution_id: agent_exec_id
                                                            .to_string(),
                                                        session_generation_id:
                                                            session_generation_id.clone(),
                                                        capture_phase:
                                                            CapturePhase::PreCompletionRepair,
                                                        active_proposal_id: Some("088".to_string()),
                                                        baseline: p088_post_original_fingerprint
                                                            .as_ref(),
                                                    },
                                                )
                                                .await
                                                {
                                                    Ok(fingerprint) => {
                                                        let _ = persist_p088_worktree_fingerprint(
                                                            &run.artifact_root,
                                                            agent_exec_id,
                                                            &fingerprint,
                                                        )
                                                        .await;
                                                        Some(fingerprint)
                                                    }
                                                    Err(error) => {
                                                        warn!(
                                                            run_id = %run_id,
                                                            stage_id = %stage_id,
                                                            agent_id = %agent_id,
                                                            agent_execution_id = %agent_exec_id,
                                                            error = %error,
                                                            "P088 pre-completion repair worktree fingerprint capture failed"
                                                        );
                                                        None
                                                    }
                                                }
                                            } else {
                                                None
                                            };

                                        // REL-r2-1 / P079-SEC-HIGH-002: transition lease to prompt_sent
                                        // BEFORE ACP bytes are transmitted. If the transition cannot be
                                        // durably committed, break the labeled block and skip dispatch
                                        // entirely (fail-closed). Recovery treats reserved as
                                        // not-yet-dispatched; it MUST NOT re-issue after prompt_sent.
                                        'p079_repair_dispatch: {
                                            // P079 MISSING-006: combined eligibility gate — bail if run is
                                            // cancelling, waiting_approval, or has a blocking workflow conflict.
                                            if p079_run_is_cancelling {
                                                // Distinguish approval/conflict skips (status=skipped) from
                                                // operator cancellation (status=cancelled) per proposal budget table.
                                                let (
                                                    term_status,
                                                    term_category,
                                                    term_action,
                                                    lease_result,
                                                    skip_reason,
                                                ) = if p079_run_is_waiting_approval {
                                                    (
                                                        "skipped",
                                                        "skipped",
                                                        "operator_resolve_approval",
                                                        "skipped_ineligible",
                                                        "waiting_approval",
                                                    )
                                                } else if p079_has_blocking_conflict {
                                                    (
                                                        "skipped",
                                                        "skipped",
                                                        "operator_resolve_workflow_conflict",
                                                        "skipped_ineligible",
                                                        "blocking_workflow_conflict",
                                                    )
                                                } else {
                                                    (
                                                        "cancelled",
                                                        "cancelled",
                                                        "cancel_acknowledged",
                                                        "cancelled",
                                                        "run_cancelling",
                                                    )
                                                };
                                                warn!(
                                                    run_id = %run_id,
                                                    stage_id = %stage_id,
                                                    skip_reason = %skip_reason,
                                                    "P079 repair dispatch skipped: ineligible run state"
                                                );
                                                let cancel_ts = chrono::Utc::now().to_rfc3339();
                                                if let Some(ref attempt_id) = p079_repair_attempt_id
                                                {
                                                    if let Some(ref lease_key) =
                                                        p079_repair_lease_key
                                                    {
                                                        if let Err(e) = ocr_repo::settle_terminal_event_and_lease(
                                                    &self.pool, attempt_id, lease_key,
                                                    term_status, term_category,
                                                    term_action, None,
                                                    lease_result, &cancel_ts,
                                                ).await {
                                                    error!(
                                                        repair_attempt_id = %attempt_id,
                                                        error = %e,
                                                        "P079: failed to settle ineligible repair event"
                                                    );
                                                }
                                                    } else if let Err(e) =
                                                        ocr_repo::update_repair_event_status(
                                                            &self.pool,
                                                            attempt_id,
                                                            term_status,
                                                            term_category,
                                                            term_action,
                                                            None,
                                                            &cancel_ts,
                                                        )
                                                        .await
                                                    {
                                                        error!(
                                                            repair_attempt_id = %attempt_id,
                                                            error = %e,
                                                            "P079: failed to update ineligible repair event"
                                                        );
                                                    }
                                                }
                                                break 'p079_repair_dispatch;
                                            }
                                            // P079 MISSING-006: Junie provider_mode_mismatch_risk eligibility
                                            // gate. If the provider is Junie and the failure is a
                                            // provider_mode_mismatch (plan output instead of required output),
                                            // same-session repair is skipped as `provider_mode_mismatch_risk`.
                                            // Fallback may run only if frozen policy allows it (not yet wired).
                                            let p079_is_junie =
                                                provider.eq_ignore_ascii_case("junie");
                                            let p079_is_mode_mismatch = matches!(
                                        &validation.failure_class,
                                        Some(domain::validation::ValidationFailureClass::ProviderModeMismatch)
                                    );
                                            if p079_is_junie && p079_is_mode_mismatch {
                                                warn!(
                                                    run_id = %run_id,
                                                    stage_id = %stage_id,
                                                    agent_execution_id = %agent_exec_id,
                                                    "P079 repair dispatch skipped: Junie provider_mode_mismatch_risk \
                                                     (plan output detected; same-session repair not eligible)"
                                                );
                                                let skip_ts = chrono::Utc::now().to_rfc3339();
                                                if let Some(ref attempt_id) = p079_repair_attempt_id
                                                {
                                                    if let Some(ref lease_key) =
                                                        p079_repair_lease_key
                                                    {
                                                        if let Err(e) = ocr_repo::settle_terminal_event_and_lease(
                                                    &self.pool, attempt_id, lease_key,
                                                    "skipped", "skipped",
                                                    "manual_investigation",
                                                    Some("blocked_provider_mode_mismatch"),
                                                    "skipped_ineligible", &skip_ts,
                                                ).await {
                                                    error!(
                                                        repair_attempt_id = %attempt_id,
                                                        error = %e,
                                                        "P079: failed to settle junie_mismatch_risk skip"
                                                    );
                                                }
                                                    } else if let Err(e) =
                                                        ocr_repo::update_repair_event_status(
                                                            &self.pool,
                                                            attempt_id,
                                                            "skipped",
                                                            "skipped",
                                                            "manual_investigation",
                                                            Some("blocked_provider_mode_mismatch"),
                                                            &skip_ts,
                                                        )
                                                        .await
                                                    {
                                                        error!(
                                                            repair_attempt_id = %attempt_id,
                                                            error = %e,
                                                            "P079: failed to update junie_mismatch_risk skip"
                                                        );
                                                    }
                                                }
                                                break 'p079_repair_dispatch;
                                            }
                                            // SEC-P079-001: fail-closed permission posture guard.
                                            // When the provider runs with full-access or bypassPermissions
                                            // (all current production providers), the ACP transport can only
                                            // intercept voluntary session/request_permission messages — it
                                            // cannot prevent direct file writes. Repair is blocked until the
                                            // runtime provides enforceable server-side restrictions.
                                            if p079_permission_enforcement_advisory {
                                                // advisory_posture_not_enforceable: production same-session repair
                                                // is blocked until the provider runtime exposes server-side
                                                // filesystem/tool/network restrictions (SEC-P079-HIGH-003).
                                                warn!(
                                                    run_id = %run_id,
                                                    stage_id = %stage_id,
                                                    agent_execution_id = %agent_exec_id,
                                                    "P079 repair dispatch: advisory_posture_not_enforceable — \
                                                     provider runs with full-access/bypassPermissions; enforceable \
                                                     sandbox required before production repair dispatch \
                                                     (SEC-P079-HIGH-003)"
                                                );
                                                if let Some(ref attempt_id) = p079_repair_attempt_id
                                                {
                                                    let skip_ts = chrono::Utc::now().to_rfc3339();
                                                    if let Some(ref lease_key) =
                                                        p079_repair_lease_key
                                                    {
                                                        if let Err(e) = ocr_repo::settle_terminal_event_and_lease(
                                                    &self.pool, attempt_id, lease_key,
                                                    "skipped", "skipped",
                                                    "manual_investigation",
                                                    None,
                                                    "skipped_ineligible", &skip_ts,
                                                ).await {
                                                    error!(
                                                        repair_attempt_id = %attempt_id,
                                                        error = %e,
                                                        "P079 advisory fail-closed: settlement error; \
                                                         lease may remain reserved until TTL sweep"
                                                    );
                                                }
                                                    } else if let Err(e) =
                                                        ocr_repo::update_repair_event_status(
                                                            &self.pool,
                                                            attempt_id,
                                                            "skipped",
                                                            "skipped",
                                                            "manual_investigation",
                                                            None,
                                                            &skip_ts,
                                                        )
                                                        .await
                                                    {
                                                        error!(
                                                            repair_attempt_id = %attempt_id,
                                                            error = %e,
                                                            "P079 advisory fail-closed: event status update \
                                                             error; event may remain in_progress until TTL sweep"
                                                        );
                                                    }
                                                }
                                                break 'p079_repair_dispatch;
                                            }
                                            // MISSING-001/002: transcript recovery gate — if transcript recovery
                                            // already accepted outputs, skip same-session ACP dispatch.
                                            // (Currently always false until full attribution scan is implemented.)
                                            if p079_transcript_recovery_succeeded {
                                                info!(
                                                    run_id = %run_id,
                                                    stage_id = %stage_id,
                                                    "P079 transcript recovery accepted; skipping same-session repair turn"
                                                );
                                                p079_repair_succeeded = true;
                                                if let (
                                                    Some(transcript_settlement),
                                                    Some(transcript_validation),
                                                ) = (
                                                    p079_transcript_recovery_settlement.take(),
                                                    p079_transcript_recovery_validation.take(),
                                                ) {
                                                    materialize_validated_discovery_decisions(
                                                        &declared_outputs,
                                                        &transcript_settlement,
                                                        &transcript_validation,
                                                        Some(&trusted_output_root_for_run(&run)),
                                                    )?;
                                                    declared_output_settlement =
                                                        Some(transcript_settlement);
                                                    p079_repair_materialized_outer = true;
                                                    p079_recovered_final_settlement_outer =
                                                        "valid_outputs_from_transcript_recovery";
                                                    p079_repair_attempt_id_outer =
                                                        p079_repair_attempt_id.clone();
                                                    p079_repair_lease_key_outer =
                                                        p079_repair_lease_key.clone();
                                                    p079_repair_lease_inserted_outer =
                                                        p079_repair_lease_inserted;
                                                    if let Some(ref attempt_id) =
                                                        p079_repair_attempt_id
                                                    {
                                                        let p079_now =
                                                            chrono::Utc::now().to_rfc3339();
                                                        let transcript_json = serde_json::json!({
                                                            "result": "accepted",
                                                            "recovery_source": "transcript",
                                                            "recovery_parser_version": domain::output_contract_repair::OutputContractRepairEvidence::RECOVERY_PARSER_VERSION,
                                                        }).to_string();
                                                        if let Err(e) =
                                                            ocr_repo::update_repair_event_subobjects(
                                                                &self.pool,
                                                                attempt_id,
                                                                None,
                                                                Some(&transcript_json),
                                                                None,
                                                                None,
                                                                false,
                                                                false,
                                                                &p079_now,
                                                            )
                                                            .await
                                                        {
                                                            error!(
                                                                repair_attempt_id = %attempt_id,
                                                                error = %e,
                                                                "P079: failed to persist accepted transcript recovery subobject"
                                                            );
                                                        }
                                                    }
                                                }
                                                break 'p079_repair_dispatch;
                                            }
                                            if let Some(ref lease_key) = p079_repair_lease_key {
                                                let dispatch_ts = chrono::Utc::now().to_rfc3339();
                                                if let Err(lease_err) =
                                                    ocr_repo::transition_lease_to_prompt_sent(
                                                        &self.pool,
                                                        lease_key,
                                                        &dispatch_ts,
                                                        &dispatch_ts,
                                                    )
                                                    .await
                                                {
                                                    error!(
                                                        run_id = %run_id,
                                                        stage_id = %stage_id,
                                                        lease_key = %lease_key,
                                                        error = %lease_err,
                                                        "P079 repair lease transition to prompt_sent failed; dispatch blocked (fail-closed)"
                                                    );
                                                    break 'p079_repair_dispatch;
                                                }
                                            } else {
                                                error!(
                                                    run_id = %run_id,
                                                    stage_id = %stage_id,
                                                    "P079 repair lease key missing; dispatch blocked (fail-closed)"
                                                );
                                                break 'p079_repair_dispatch;
                                            }
                                            match self
                                                .acp
                                                .prompt_session(&session_generation_id, repair_req)
                                                .await
                                            {
                                                Ok(repair_result) => {
                                                    output_contract_repair_turn_count += 1;
                                                    if p088_completion_eligible {
                                                        p088_completion_repair_text_capture = Some(
                                                            repair_result
                                                                .completion_text_capture
                                                                .clone(),
                                                        );
                                                        p088_completion_repair_runtime_receipt =
                                                            repair_result.runtime_receipt.clone();
                                                        if let Some(runtime_receipt) =
                                                            repair_result.runtime_receipt.as_ref()
                                                        {
                                                            if let Ok(receipt_record) =
                                                        runtime_prompt_receipt_record_from_receipt(
                                                            agent_exec_id,
                                                            runtime_receipt,
                                                            chrono::Utc::now(),
                                                            "code_writer_completion_repair",
                                                            output_contract_repair_turn_count,
                                                            "code_writer_completion_repair_v1",
                                                            "1",
                                                            &repair_prompt_text,
                                                            "missing_required_outputs",
                                                            p088_repair_prompt_artifact_path
                                                                .as_deref(),
                                                            p088_expected_output_snapshot
                                                                .as_ref()
                                                                .map(|snapshot| {
                                                                    snapshot.0.as_str()
                                                                }),
                                                            p088_expected_output_snapshot
                                                                .as_ref()
                                                                .map(|snapshot| {
                                                                    snapshot.1.as_str()
                                                                }),
                                                        )
                                                    {
                                                        p088_completion_repair_runtime_prompt_receipt =
                                                        Some(receipt_record.clone());
                                                        if let Err(error) =
                                                    agent_execution_runtime_receipts::upsert_prompt_receipt(
                                                        &self.pool,
                                                        &receipt_record,
                                                    )
                                                    .await
                                                {
                                                    warn!(
                                                        run_id = %run_id,
                                                        stage_id = %stage_id,
                                                        agent_id = %agent_id,
                                                        agent_execution_id = %agent_exec_id,
                                                        error = %error,
                                                        "Failed to persist P088 completion repair runtime receipt"
                                                    );
                                                }
                                                    }
                                                        }
                                                    }
                                                    if !p088_completion_eligible {
                                                        if let Some(runtime_receipt) =
                                                            repair_result.runtime_receipt.as_ref()
                                                        {
                                                            if let Ok(receipt_record) =
                                                        runtime_prompt_receipt_record_from_receipt(
                                                            agent_exec_id,
                                                            runtime_receipt,
                                                            chrono::Utc::now(),
                                                            "output_contract_repair",
                                                            output_contract_repair_turn_count,
                                                            "output_contract_repair_v1",
                                                            "1",
                                                            &repair_prompt_text,
                                                            "missing_required_outputs",
                                                            None,
                                                            None,
                                                            None,
                                                        )
                                                    {
                                                        if let Err(error) =
                                                        agent_execution_runtime_receipts::upsert_prompt_receipt(
                                                            &self.pool,
                                                            &receipt_record,
                                                        )
                                                        .await
                                                    {
                                                        warn!(
                                                            run_id = %run_id,
                                                            stage_id = %stage_id,
                                                            agent_id = %agent_id,
                                                            agent_execution_id = %agent_exec_id,
                                                            error = %error,
                                                            "Failed to persist output contract repair runtime receipt"
                                                        );
                                                    }
                                                    }
                                                        }
                                                    }
                                                    let p088_completion_repair_mutation_failure =
                                                        if p088_completion_eligible
                                                            && worktree_write_enabled
                                                        {
                                                            match capture_worktree_fingerprint_v1(
                                                    WorktreeFingerprintInput {
                                                        worktree_root: PathBuf::from(
                                                            &effective_working_directory,
                                                        ),
                                                        run_id: run_id.to_string(),
                                                        stage_execution_id: stage_execution_id
                                                            .map(|id| id.to_string())
                                                            .unwrap_or_else(|| stage_id.clone()),
                                                        agent_execution_id: agent_exec_id
                                                            .to_string(),
                                                        session_generation_id:
                                                            session_generation_id.clone(),
                                                        capture_phase:
                                                            CapturePhase::PostCompletionRepair,
                                                        active_proposal_id: Some("088".to_string()),
                                                        baseline:
                                                            p088_pre_completion_repair_fingerprint
                                                                .as_ref(),
                                                    },
                                                )
                                                .await
                                                {
                                                    Ok(fingerprint) => {
                                                        let _ = persist_p088_worktree_fingerprint(
                                                            &run.artifact_root,
                                                            agent_exec_id,
                                                            &fingerprint,
                                                        )
                                                        .await;
                                                        (fingerprint
                                                        .summary
                                                        .current_attempt_changed_path_count
                                                        > 0)
                                                        .then_some(
                                                            "unexpected_worktree_mutation_during_completion_repair",
                                                        )
                                                    }
                                                    Err(error) => {
                                                        warn!(
                                                            run_id = %run_id,
                                                            stage_id = %stage_id,
                                                            agent_id = %agent_id,
                                                            agent_execution_id = %agent_exec_id,
                                                            error = %error,
                                                            "P088 post-completion repair worktree fingerprint capture failed"
                                                        );
                                                        Some("completion_repair_mutation_guard_unavailable")
                                                    }
                                                }
                                                        } else {
                                                            None
                                                        };
                                                    if let Some(failure_kind) =
                                                        p088_completion_repair_mutation_failure
                                                    {
                                                        p088_completion_turn_result =
                                                            Some(failure_kind.to_string());
                                                        warn!(
                                                            run_id = %run_id,
                                                            stage_id = %stage_id,
                                                            agent_id = %agent_id,
                                                            agent_execution_id = %agent_exec_id,
                                                            session_generation_id = %session_generation_id,
                                                            failure_kind,
                                                            "P088 completion repair rejected by mutation guard"
                                                        );
                                                        self.record_output_contract_repair_event(
                                            policy_decision.as_ref(),
                                            domain::session::SessionEventType::OutputContractRepairFailed,
                                            serde_json::json!({
                                                "agent_execution_id": agent_exec_id.to_string(),
                                                "stage_execution_id": stage_execution_id.map(|id| id.to_string()),
                                                "failure_kind": failure_kind,
                                            }),
                                            run_id,
                                            &stage_id,
                                            &agent_id,
                                        )
                                        .await;
                                                        if p088_completion_eligible {
                                                            self.record_code_writer_completion_event(
                                                policy_decision.as_ref(),
                                                domain::session::SessionEventType::CodeWriterCompletionFailed,
                                                serde_json::json!({
                                                    "agent_execution_id": agent_exec_id.to_string(),
                                                    "stage_execution_id": stage_execution_id.map(|id| id.to_string()),
                                                    "repair_turn_count": output_contract_repair_turn_count,
                                                    "result": "failed_unexpected_worktree_mutation",
                                                    "failure_kind": failure_kind,
                                                }),
                                                run_id,
                                                &stage_id,
                                                &agent_id,
                                            )
                                            .await;
                                                        }
                                                    } else {
                                                        match Ok::<_, anyhow::Error>(
                                                    build_declared_output_discovery_settlement_with_generated_run_state(
                                                        &expected_outputs,
                                                        &repair_result.discovered_artifacts,
                                                        &repair_result.pre_prompt_expected_outputs,
                                                        &StdDiscoveryFilesystem,
                                                        generated_run_state.as_ref(),
                                                    ),
                                                ) {
                                                    Ok(repair_settlement) => {
                                                        let repair_captured =
                                                    build_captured_outputs_from_discovery_decisions(
                                                        &declared_outputs,
                                                        &repair_settlement.decisions,
                                                        &repair_settlement.accepted_payloads,
                                                    );
                                                        let merged_repair_settlement =
                                                        declared_output_settlement
                                                            .as_ref()
                                                            .map(|original_settlement| {
                                                                merge_repair_discovery_settlements(
                                                                    original_settlement,
                                                                    &repair_settlement,
                                                                )
                                                            })
                                                            .unwrap_or_else(|| {
                                                                repair_settlement.clone()
                                                            });
                                                        let merged_repair_captured =
                                                            merge_repair_captured_outputs(
                                                                &captured,
                                                                &repair_captured,
                                                            );
                                                        let (
                                                            repair_found_count,
                                                            repair_missing_count,
                                                            repair_stale_count,
                                                            repair_rejected_count,
                                                        ) = output_discovery_decision_counts(
                                                            &repair_settlement.decisions,
                                                        );
                                                        let repair_validation = self
                                                .validate_task_outputs_with_conflict_resolution_context(
                                                    run_id,
                                                    &stage_id,
                                                    &agent_id,
                                                    &merged_repair_captured,
                                                )
                                                .await?;
                                                        let staged_repair_materialization =
                                                            // DEFECT-001 fix: only stage when the overall
                                                            // repair validation succeeded. Without this guard
                                                            // a partial repair (one valid output, one missing)
                                                            // could be staged and later committed by
                                                            // persist_p088_code_writer_completion_receipt,
                                                            // violating P079's all-or-nothing settlement.
                                                            if p090_staged_repair_settlement_enabled(
                                                                &provider,
                                                            ) && stage_execution_id.is_some()
                                                                && repair_validation.failure_class.is_none()
                                                            {
                                                                Some(stage_p090_repair_materialization(
                                                                &run.artifact_root,
                                                                run_id,
                                                                &stage_id,
                                                                stage_execution_id
                                                                    .expect("checked above"),
                                                                agent_exec_id,
                                                                result
                                                                    .session_generation_id
                                                                    .as_deref()
                                                                    .or(Some(
                                                                        session_generation_id
                                                                            .as_str(),
                                                                    )),
                                                                output_contract_repair_turn_count,
                                                                &format!(
                                                                    "{}:code_writer_completion_receipt_v1",
                                                                    agent_exec_id
                                                                ),
                                                                &declared_outputs,
                                                                &repair_settlement,
                                                                &repair_validation,
                                                                chrono::Utc::now(),
                                                            )?)
                                                            } else if repair_validation
                                                                .failure_class
                                                                .is_none()
                                                            {
                                                                None
                                                            } else {
                                                                None
                                                            };
                                                        let repair_materialized_partially =
                                                            repair_validation
                                                                .failure_class
                                                                .is_some()
                                                                && repair_found_count > 0;
                                                        p090_staged_repair_materialization =
                                                            staged_repair_materialization;
                                                        declared_output_settlement =
                                                            Some(merged_repair_settlement);
                                                        if repair_validation.failure_class.is_none()
                                                        {
                                                            // P079: mark that the repair turn produced
                                                            // valid outputs so import_declared_contract_outputs
                                                            // records ValidOutputsFromRepair, not
                                                            // ValidOutputsFromCompletedExecution.
                                                            p079_repair_succeeded = true;
                                                            if p088_completion_eligible {
                                                                p088_completion_turn_result =
                                                                    Some("succeeded".to_string());
                                                            }
                                                            // P079-SEC-HIGH-001: extract permission
                                                            // decisions before repair_result is moved.
                                                            let p079_perm_decisions_accepted = repair_result
                                                                .runtime_receipt.as_ref()
                                                                .map(|r| p079_permission_decisions_from_receipt(r));
                                                            merge_contract_repair_result(
                                                                &mut result,
                                                                repair_result,
                                                            );
                                                            info!(
                                                                run_id = %run_id,
                                                                stage_id = %stage_id,
                                                                agent_id = %agent_id,
                                                                agent_execution_id = %agent_exec_id,
                                                                session_generation_id = %session_generation_id,
                                                                repair_found_count,
                                                                repair_missing_count,
                                                                repair_stale_count,
                                                                repair_rejected_count,
                                                                "Output contract repair turn produced valid declared outputs"
                                                            );
                                                            self.record_output_contract_repair_event(
                                                        policy_decision.as_ref(),
                                                        domain::session::SessionEventType::OutputContractRepairSucceeded,
                                                        serde_json::json!({
                                                            "agent_execution_id": agent_exec_id.to_string(),
                                                            "stage_execution_id": stage_execution_id.map(|id| id.to_string()),
                                                            "repair_found_count": repair_found_count,
                                                            "repair_missing_count": repair_missing_count,
                                                            "repair_stale_count": repair_stale_count,
                                                            "repair_rejected_count": repair_rejected_count,
                                                        }),
                                                        run_id,
                                                        &stage_id,
                                                        &agent_id,
                                                    )
                                                    .await;
                                                            // SEC-P079-SETTLEMENT-001: materialize
                                                            // validated outputs BEFORE advancing the DB
                                                            // evidence row to "recovered". A crash after
                                                            // file write but before DB settle leaves the
                                                            // evidence row in_progress; recovery will
                                                            // re-validate and re-settle. Settling first
                                                            // risks a false-recovered state because the
                                                            // evidence row does not store payload bytes.
                                                            let materialize_result = materialize_validated_discovery_decisions(
                                                                &declared_outputs,
                                                                &repair_settlement,
                                                                &repair_validation,
                                                                Some(&trusted_output_root_for_run(&run)),
                                                            );
                                                            // P079: update evidence row to recovered only
                                                            // after materialization succeeds.
                                                            // SEC-MED-001: use explicit error handling so
                                                            // failures are visible in logs; a silent
                                                            // best-effort swallow can leave in_progress
                                                            // evidence rows that confuse operator readback.
                                                            if materialize_result.is_ok() {
                                                            if let Some(ref attempt_id) = p079_repair_attempt_id {
                                                                let p079_now = chrono::Utc::now().to_rfc3339();
                                                                let repair_json = serde_json::json!({
                                                                    "result": "accepted",
                                                                    "turn_count": output_contract_repair_turn_count,
                                                                    "repair_attempt_id": attempt_id,
                                                                }).to_string();
                                                                if let Err(e) = ocr_repo::update_repair_event_subobjects(
                                                                    &self.pool, attempt_id,
                                                                    Some(&repair_json), None, None,
                                                                    p079_perm_decisions_accepted.as_deref(),
                                                                    true, false, &p079_now,
                                                                ).await {
                                                                    error!(
                                                                        repair_attempt_id = %attempt_id,
                                                                        error = %e,
                                                                        "P079: failed to update repair event subobjects; evidence may be incomplete"
                                                                    );
                                                                }
                                                                // SEC-P079-SETTLEMENT-002: defer the terminal
                                                                // "recovered" settle until after
                                                                // import_declared_contract_outputs commits the CAS.
                                                                // Settling here would mark evidence recovered even
                                                                // if the CAS later rejects with IgnoredLateOutputs.
                                                                // Outer vars are set so the post-import settle
                                                                // block (outside this nested scope) can access them.
                                                                p079_repair_materialized_outer = true;
                                                                p079_repair_attempt_id_outer = p079_repair_attempt_id.clone();
                                                                p079_repair_lease_key_outer = p079_repair_lease_key.clone();
                                                                p079_repair_lease_inserted_outer = p079_repair_lease_inserted;
                                                            }
                                                            }
                                                            materialize_result?;
                                                            if p088_completion_eligible {
                                                                self.record_code_writer_completion_event(
                                                            policy_decision.as_ref(),
                                                            domain::session::SessionEventType::CodeWriterCompletionSucceeded,
                                                            serde_json::json!({
                                                                "agent_execution_id": agent_exec_id.to_string(),
                                                                "stage_execution_id": stage_execution_id.map(|id| id.to_string()),
                                                                "repair_turn_count": output_contract_repair_turn_count,
                                                                "result": "succeeded",
                                                                "repair_found_count": repair_found_count,
                                                                "repair_missing_count": repair_missing_count,
                                                                "repair_stale_count": repair_stale_count,
                                                                "repair_rejected_count": repair_rejected_count,
                                                            }),
                                                            run_id,
                                                            &stage_id,
                                                            &agent_id,
                                                        )
                                                        .await;
                                                            }
                                                        } else {
                                                            if p088_completion_eligible {
                                                                p088_completion_turn_result = Some(
                                                                    if repair_materialized_partially
                                                                    {
                                                                        "partial_outputs_materialized_missing_outputs".to_string()
                                                                    } else {
                                                                        "failed_missing_outputs"
                                                                            .to_string()
                                                                    },
                                                                );
                                                            }
                                                            let repair_failed_outputs =
                                                                failed_output_validation_details(
                                                                    &repair_validation,
                                                                );
                                                            warn!(
                                                                run_id = %run_id,
                                                                stage_id = %stage_id,
                                                                agent_id = %agent_id,
                                                                agent_execution_id = %agent_exec_id,
                                                                session_generation_id = %session_generation_id,
                                                                repair_found_count,
                                                                repair_missing_count,
                                                                repair_stale_count,
                                                                repair_rejected_count,
                                                                failed_output_count = repair_failed_outputs.len(),
                                                                failure = ?repair_validation.failure_summary,
                                                                "Output contract repair turn did not produce valid declared outputs"
                                                            );
                                                            self.record_output_contract_repair_event(
                                                        policy_decision.as_ref(),
                                                        domain::session::SessionEventType::OutputContractRepairFailed,
                                                        serde_json::json!({
                                                            "agent_execution_id": agent_exec_id.to_string(),
                                                            "stage_execution_id": stage_execution_id.map(|id| id.to_string()),
                                                            "failure_kind": "validation_failed",
                                                            "failure_summary": repair_validation.failure_summary,
                                                            "repair_found_count": repair_found_count,
                                                            "repair_missing_count": repair_missing_count,
                                                            "repair_stale_count": repair_stale_count,
                                                            "repair_rejected_count": repair_rejected_count,
                                                            "failed_outputs": repair_failed_outputs,
                                                        }),
                                                        run_id,
                                                        &stage_id,
                                                        &agent_id,
                                                    )
                                                    .await;
                                                            // P079: update evidence row to blocked.
                                                            // SEC-MED-001: explicit error handling so failures are
                                                            // visible in logs rather than silently swallowed.
                                                            if let Some(ref attempt_id) = p079_repair_attempt_id {
                                                                let p079_now = chrono::Utc::now().to_rfc3339();
                                                                let repair_json = serde_json::json!({
                                                                    "result": "rejected_invalid",
                                                                    "turn_count": output_contract_repair_turn_count,
                                                                    "repair_attempt_id": attempt_id,
                                                                }).to_string();
                                                                // Persist permission decisions from the repair turn receipt.
                                                                let perm_decisions_json = repair_result
                                                                    .runtime_receipt.as_ref()
                                                                    .map(|r| p079_permission_decisions_from_receipt(r));
                                                                if let Err(e) = ocr_repo::update_repair_event_subobjects(
                                                                    &self.pool, attempt_id,
                                                                    Some(&repair_json), None, None,
                                                                    perm_decisions_json.as_deref(),
                                                                    true, false, &p079_now,
                                                                ).await {
                                                                    error!(
                                                                        repair_attempt_id = %attempt_id,
                                                                        error = %e,
                                                                        "P079: failed to update blocked repair event subobjects; evidence may be incomplete"
                                                                    );
                                                                }
                                                                let p079_final_settlement = match &repair_validation.failure_class {
                                                                    Some(domain::validation::ValidationFailureClass::InvalidRequiredOutputs) => "blocked_invalid_required_outputs",
                                                                    Some(domain::validation::ValidationFailureClass::ProviderModeMismatch) => "blocked_provider_mode_mismatch",
                                                                    _ => "blocked_missing_required_outputs",
                                                                };
                                                                // DEFECT-004 fix: atomically settle status+lease in one transaction
                                                                // to eliminate the crash window between status update and lease settle.
                                                                if p079_repair_lease_inserted {
                                                                    if let Some(ref lease_key) = p079_repair_lease_key {
                                                                        if let Err(e) = ocr_repo::settle_terminal_event_and_lease(
                                                                            &self.pool, attempt_id, lease_key,
                                                                            "blocked", "blocked", "inspect_repair_evidence",
                                                                            Some(p079_final_settlement), "rejected_invalid",
                                                                            &p079_now,
                                                                        ).await {
                                                                            error!(
                                                                                repair_attempt_id = %attempt_id,
                                                                                lease_key = %lease_key,
                                                                                error = %e,
                                                                                "P079: failed to atomically settle blocked repair event+lease; evidence may show stale in_progress"
                                                                            );
                                                                        }
                                                                    } else if let Err(e) = ocr_repo::update_repair_event_status(
                                                                        &self.pool, attempt_id,
                                                                        "blocked", "blocked", "inspect_repair_evidence",
                                                                        Some(p079_final_settlement), &p079_now,
                                                                    ).await {
                                                                        error!(
                                                                            repair_attempt_id = %attempt_id,
                                                                            error = %e,
                                                                            "P079: failed to update repair event status to blocked; evidence may show stale in_progress"
                                                                        );
                                                                    }
                                                                } else if let Err(e) = ocr_repo::update_repair_event_status(
                                                                    &self.pool, attempt_id,
                                                                    "blocked", "blocked", "inspect_repair_evidence",
                                                                    Some(p079_final_settlement), &p079_now,
                                                                ).await {
                                                                    error!(
                                                                        repair_attempt_id = %attempt_id,
                                                                        error = %e,
                                                                        "P079: failed to update repair event status to blocked; evidence may show stale in_progress"
                                                                    );
                                                                }
                                                            }
                                                            if p088_completion_eligible {
                                                                self.record_code_writer_completion_event(
                                                            policy_decision.as_ref(),
                                                            domain::session::SessionEventType::CodeWriterCompletionFailed,
                                                            serde_json::json!({
                                                                "agent_execution_id": agent_exec_id.to_string(),
                                                                "stage_execution_id": stage_execution_id.map(|id| id.to_string()),
                                                                "repair_turn_count": output_contract_repair_turn_count,
                                                                "result": "failed_missing_outputs",
                                                                "failure_kind": "validation_failed",
                                                                "failure_summary": repair_validation.failure_summary,
                                                                "repair_found_count": repair_found_count,
                                                                "repair_missing_count": repair_missing_count,
                                                                "repair_stale_count": repair_stale_count,
                                                                "repair_rejected_count": repair_rejected_count,
                                                                "failed_outputs": repair_failed_outputs,
                                                            }),
                                                            run_id,
                                                            &stage_id,
                                                            &agent_id,
                                                        )
                                                        .await;
                                                            }
                                                        }
                                                    }
                                                    Err(error) => {
                                                        if p088_completion_eligible {
                                                            p088_completion_turn_result = Some(
                                                                "failed_missing_outputs"
                                                                    .to_string(),
                                                            );
                                                        }
                                                        warn!(
                                                            run_id = %run_id,
                                                            stage_id = %stage_id,
                                                            agent_id = %agent_id,
                                                            agent_execution_id = %agent_exec_id,
                                                            session_generation_id = %session_generation_id,
                                                            error = %error,
                                                            "Output contract repair settlement failed"
                                                        );
                                                        self.record_output_contract_repair_event(
                                                    policy_decision.as_ref(),
                                                    domain::session::SessionEventType::OutputContractRepairFailed,
                                                    serde_json::json!({
                                                        "agent_execution_id": agent_exec_id.to_string(),
                                                        "stage_execution_id": stage_execution_id.map(|id| id.to_string()),
                                                        "failure_kind": "settlement_failed",
                                                        // SEC-P079-MED-001: redact and cap error before persistence.
                                                        "error": p079_redact_transport_error(&error.to_string()),
                                                    }),
                                                    run_id,
                                                    &stage_id,
                                                    &agent_id,
                                                )
                                                .await;
                                                        // P079: update evidence row to blocked on settlement error.
                                                        // DEFECT-004 fix: atomically settle status+lease in one transaction.
                                                        if let Some(ref attempt_id) = p079_repair_attempt_id {
                                                            let p079_now = chrono::Utc::now().to_rfc3339();
                                                            if p079_repair_lease_inserted {
                                                                if let Some(ref lease_key) = p079_repair_lease_key {
                                                                    if let Err(e) = ocr_repo::settle_terminal_event_and_lease(
                                                                        &self.pool, attempt_id, lease_key,
                                                                        "blocked", "blocked", "inspect_repair_evidence",
                                                                        Some("blocked_missing_required_outputs"), "failed_transport",
                                                                        &p079_now,
                                                                    ).await {
                                                                        error!(
                                                                            repair_attempt_id = %attempt_id,
                                                                            lease_key = %lease_key,
                                                                            error = %e,
                                                                            "P079: failed to atomically settle settlement-error event+lease; evidence may show stale in_progress"
                                                                        );
                                                                    }
                                                                } else if let Err(e) = ocr_repo::update_repair_event_status(
                                                                    &self.pool, attempt_id,
                                                                    "blocked", "blocked", "inspect_repair_evidence",
                                                                    Some("blocked_missing_required_outputs"), &p079_now,
                                                                ).await {
                                                                    error!(
                                                                        repair_attempt_id = %attempt_id,
                                                                        error = %e,
                                                                        "P079: failed to update repair event status on settlement error; evidence may show stale in_progress"
                                                                    );
                                                                }
                                                            } else if let Err(e) = ocr_repo::update_repair_event_status(
                                                                &self.pool, attempt_id,
                                                                "blocked", "blocked", "inspect_repair_evidence",
                                                                Some("blocked_missing_required_outputs"), &p079_now,
                                                            ).await {
                                                                error!(
                                                                    repair_attempt_id = %attempt_id,
                                                                    error = %e,
                                                                    "P079: failed to update repair event status on settlement error; evidence may show stale in_progress"
                                                                );
                                                            }
                                                        }
                                                        if p088_completion_eligible {
                                                            self.record_code_writer_completion_event(
                                                        policy_decision.as_ref(),
                                                        domain::session::SessionEventType::CodeWriterCompletionFailed,
                                                        serde_json::json!({
                                                            "agent_execution_id": agent_exec_id.to_string(),
                                                            "stage_execution_id": stage_execution_id.map(|id| id.to_string()),
                                                            "repair_turn_count": output_contract_repair_turn_count,
                                                            "result": "failed_missing_outputs",
                                                            "failure_kind": "settlement_failed",
                                                            // SEC-P079-MED-005: redact before persistence;
                                                            // raw errors can contain paths, prompts, or tokens.
                                                            "error": p079_redact_transport_error(&error.to_string()),
                                                        }),
                                                        run_id,
                                                        &stage_id,
                                                        &agent_id,
                                                    )
                                                    .await;
                                                        }
                                                    }
                                                }
                                                    }
                                                }
                                                Err(error) => {
                                                    // P079-SEC-HIGH-001: distinguish unsafe_continuation
                                                    // (posture denial) from generic transport errors.
                                                    let repair_receipt =
                                                        acp::runtime_receipt_from_error(&error);
                                                    let is_unsafe_continuation = repair_receipt
                                                        .map(|r| r.p079_unsafe_continuation)
                                                        .unwrap_or(false);
                                                    let (
                                                        failure_kind,
                                                        p079_final_settlement,
                                                        p079_status,
                                                        recommended_action,
                                                        lease_result,
                                                    ) = if is_unsafe_continuation {
                                                        (
                                                            "unsafe_continuation",
                                                            "blocked_missing_required_outputs",
                                                            "failed",
                                                            "inspect_repair_evidence",
                                                            "rejected_invalid",
                                                        )
                                                    } else {
                                                        (
                                                            "prompt_failed",
                                                            "failed_transport",
                                                            "blocked",
                                                            "retry_after_transport_restored",
                                                            "failed_transport",
                                                        )
                                                    };
                                                    if p088_completion_eligible {
                                                        p088_completion_turn_result = Some(
                                                            "failed_missing_outputs".to_string(),
                                                        );
                                                    }
                                                    if is_unsafe_continuation {
                                                        warn!(
                                                            run_id = %run_id,
                                                            stage_id = %stage_id,
                                                            agent_id = %agent_id,
                                                            agent_execution_id = %agent_exec_id,
                                                            session_generation_id = %session_generation_id,
                                                            "P079 repair turn terminated: unsafe_continuation (non-canonical permission denied)"
                                                        );
                                                    } else {
                                                        warn!(
                                                            run_id = %run_id,
                                                            stage_id = %stage_id,
                                                            agent_id = %agent_id,
                                                            agent_execution_id = %agent_exec_id,
                                                            session_generation_id = %session_generation_id,
                                                            error = %error,
                                                            "Output contract repair turn failed"
                                                        );
                                                    }
                                                    self.record_output_contract_repair_event(
                                        policy_decision.as_ref(),
                                        domain::session::SessionEventType::OutputContractRepairFailed,
                                        serde_json::json!({
                                            "agent_execution_id": agent_exec_id.to_string(),
                                            "stage_execution_id": stage_execution_id.map(|id| id.to_string()),
                                            "failure_kind": failure_kind,
                                            // SEC-P079-003: redact raw transport errors before persistence
                                            // to prevent prompt fragments or credential-like text leaking
                                            // through session event, GraphQL, or MCP readback paths.
                                            "error": p079_redact_transport_error(&error.to_string()),
                                        }),
                                        run_id,
                                        &stage_id,
                                        &agent_id,
                                    )
                                    .await;
                                                    // P079: update evidence row (best-effort for subobjects;
                                                    // atomic for terminal status + lease — DEFECT-004 fix).
                                                    if let Some(ref attempt_id) =
                                                        p079_repair_attempt_id
                                                    {
                                                        let p079_now =
                                                            chrono::Utc::now().to_rfc3339();
                                                        // Persist repair JSON + permission decisions (best-effort, before tx).
                                                        let perm_decisions_json = repair_receipt
                                                    .map(|r| p079_permission_decisions_from_receipt(r));
                                                        let repair_json = serde_json::json!({
                                                    "result": if is_unsafe_continuation { "rejected_invalid" } else { "failed_transport" },
                                                    "turn_count": output_contract_repair_turn_count,
                                                    "repair_attempt_id": attempt_id,
                                                    "failure_subtype": if is_unsafe_continuation { "unsafe_continuation" } else { "transport_error" },
                                                }).to_string();
                                                        if let Err(e) = ocr_repo::update_repair_event_subobjects(
                                                    &self.pool, attempt_id,
                                                    Some(&repair_json), None, None,
                                                    perm_decisions_json.as_deref(),
                                                    true, false, &p079_now,
                                                ).await {
                                                    error!(
                                                        repair_attempt_id = %attempt_id,
                                                        error = %e,
                                                        "P079: failed to update repair event subobjects on error path; evidence may be incomplete"
                                                    );
                                                }
                                                        // DEFECT-001 fix: promote initial_failure_subtype
                                                        // to the top-level field for unsafe_continuation.
                                                        if is_unsafe_continuation {
                                                            if let Err(e) = ocr_repo::update_initial_failure_subtype(
                                                        &self.pool, attempt_id,
                                                        "unsafe_continuation", &p079_now,
                                                    ).await {
                                                        error!(
                                                            repair_attempt_id = %attempt_id,
                                                            error = %e,
                                                            "P079 failed to update initial_failure_subtype for unsafe_continuation"
                                                        );
                                                    }
                                                        }
                                                        // DEFECT-004 fix: atomically settle terminal status
                                                        // and lease in a single transaction.
                                                        if p079_repair_lease_inserted {
                                                            if let Some(ref lease_key) =
                                                                p079_repair_lease_key
                                                            {
                                                                if let Err(e) = ocr_repo::settle_terminal_event_and_lease(
                                                            &self.pool, attempt_id, lease_key,
                                                            p079_status, p079_status, recommended_action,
                                                            Some(p079_final_settlement), lease_result,
                                                            &p079_now,
                                                        ).await {
                                                            error!(
                                                                repair_attempt_id = %attempt_id,
                                                                lease_key = %lease_key,
                                                                p079_status = p079_status,
                                                                error = %e,
                                                                "P079 failed to atomically settle terminal event and lease"
                                                            );
                                                        }
                                                            } else {
                                                                // Lease key missing; fall back to non-atomic status update.
                                                                if let Err(e) = ocr_repo::update_repair_event_status(
                                                            &self.pool, attempt_id,
                                                            p079_status, p079_status, recommended_action,
                                                            Some(p079_final_settlement), &p079_now,
                                                        ).await {
                                                            error!(
                                                                repair_attempt_id = %attempt_id,
                                                                error = %e,
                                                                "P079 failed to update repair event status (no lease key)"
                                                            );
                                                        }
                                                            }
                                                        } else {
                                                            // Lease was not inserted; just update status.
                                                            if let Err(e) = ocr_repo::update_repair_event_status(
                                                        &self.pool, attempt_id,
                                                        p079_status, p079_status, recommended_action,
                                                        Some(p079_final_settlement), &p079_now,
                                                    ).await {
                                                        error!(
                                                            repair_attempt_id = %attempt_id,
                                                            error = %e,
                                                            "P079 failed to update repair event status (no lease inserted)"
                                                        );
                                                    }
                                                        }
                                                    }
                                                    if p088_completion_eligible {
                                                        self.record_code_writer_completion_event(
                                            policy_decision.as_ref(),
                                            domain::session::SessionEventType::CodeWriterCompletionFailed,
                                            serde_json::json!({
                                                "agent_execution_id": agent_exec_id.to_string(),
                                                "stage_execution_id": stage_execution_id.map(|id| id.to_string()),
                                                "repair_turn_count": output_contract_repair_turn_count,
                                                "result": "failed_missing_outputs",
                                                "failure_kind": failure_kind,
                                                // SEC-P079-LOW-002: redact raw transport error on the P088
                                                // completion event for the same reason as the P079 repair
                                                // event above; provider errors can contain prompt fragments
                                                // or paths that must not reach P088 readback paths.
                                                "error": p079_redact_transport_error(&error.to_string()),
                                            }),
                                            run_id,
                                            &stage_id,
                                            &agent_id,
                                        )
                                        .await;
                                                    }
                                                }
                                            }
                                        } // 'p079_repair_dispatch labeled block (fail-closed lease gate)
                                    } // P079-SEC-HIGH-003: close p079 evidence-committed gate
                                }
                            } else {
                                if p088_code_writer_completion_candidate {
                                    p088_completion_turn_result =
                                        Some("skipped_no_live_session".to_string());
                                }
                                warn!(
                                    run_id = %run_id,
                                    stage_id = %stage_id,
                                    agent_id = %agent_id,
                                    "Output contract repair skipped because no live session generation is available"
                                );
                                self.record_output_contract_repair_event(
                                policy_decision.as_ref(),
                                domain::session::SessionEventType::OutputContractRepairSkipped,
                                serde_json::json!({
                                    "agent_execution_id": agent_exec_id.to_string(),
                                    "stage_execution_id": stage_execution_id.map(|id| id.to_string()),
                                    "failure_kind": "missing_session_generation",
                                }),
                                run_id,
                                &stage_id,
                                &agent_id,
                            )
                            .await;
                            }
                        }
                    }
                }

                if let (Some(decision), Some(provider_session_id)) = (
                    policy_decision.as_ref(),
                    result.provider_session_id.as_deref(),
                ) {
                    let actual_input_tokens = result
                        .usage
                        .as_ref()
                        .and_then(|usage| usage.input_tokens)
                        .unwrap_or(estimated_prompt_tokens);
                    let session_turn_count =
                        decision.generation.turn_count + 1 + output_contract_repair_turn_count;
                    sessions::update_generation_usage(
                        &self.pool,
                        &decision.generation.id,
                        provider_session_id,
                        session_turn_count,
                        actual_input_tokens,
                        result.cost_cents.unwrap_or(0),
                        actual_input_tokens,
                        result
                            .usage
                            .as_ref()
                            .and_then(|usage| usage.cached_input_tokens),
                        result.usage.as_ref().and_then(|usage| usage.output_tokens),
                        result
                            .usage
                            .as_ref()
                            .and_then(|usage| usage.model_context_window),
                        chrono::Utc::now(),
                    )
                    .await?;
                    sessions::set_active_generation(
                        &self.pool,
                        &decision.lineage.id,
                        Some(&decision.generation.id),
                    )
                    .await?;
                    // P083: ensure the provider_sessions authority row exists so that
                    // ShutdownProviderSession and process-identity commands can locate it.
                    // INSERT OR IGNORE is idempotent across multi-turn reused sessions.
                    let run_id_str = run_id.to_string();
                    if let Err(e) = provider_sessions::insert_or_ignore(
                        &self.pool,
                        provider_session_id,
                        &run_id_str,
                        Some(&result.agent_execution_id.to_string()),
                        &provider,
                    )
                    .await
                    {
                        tracing::warn!(
                            provider_session_id,
                            run_id = %run_id,
                            error = %e,
                            "P083: provider_sessions::insert_or_ignore failed (non-fatal)"
                        );
                    }
                }

                // Runtime event: session finished (completed or failed)
                let event_kind = match result.status {
                    domain::agent::AgentStatus::Completed => "session_completed",
                    domain::agent::AgentStatus::Failed => "session_failed",
                    _ => "session_completed",
                };
                let _ = self
                    .events
                    .send(domain::events::DomainEvent::RuntimeStatusChanged {
                        run_id,
                        stage_id: stage_id.clone(),
                        agent_id: agent_id.clone(),
                        provider: provider.clone(),
                        event_kind: event_kind.to_string(),
                    });

                let completed_at = chrono::Utc::now();
                if is_mediation_owned {
                    // P017 R5 / REL-002: completion + attribution +
                    // transcript persistence are now atomic in a single
                    // transaction. Either the entire mediation
                    // completion lands (with cost, transcript, and
                    // attempt attribution intact) or none of it does
                    // and the orchestrator can re-drive the work item.
                    //
                    // The transcript artifact file is written BEFORE the tx
                    // (filesystem write is not transactional), but the
                    // artifact row insert + the agent_execution status update
                    // + the attribution write are bundled into one tx so a
                    // partial database state is impossible.
                    let mediation_transcript_artifact = self
                        .build_transcript_artifact_if_present(
                            &run,
                            &stage_id,
                            &agent_id,
                            &provider,
                            model.clone(),
                            agent_exec_id,
                            completed_at,
                            result.transcript_text.as_deref(),
                        )
                        .await
                        .ok()
                        .flatten();
                    let mediation_transcript_artifact_id = mediation_transcript_artifact
                        .as_ref()
                        .map(|artifact| artifact.id.to_string());
                    let usage_cost_cents = result
                        .usage
                        .as_ref()
                        .and_then(|u| u.cost_cents)
                        .or(result.cost_cents);
                    let usage_input_tokens = result.usage.as_ref().and_then(|u| u.input_tokens);
                    let usage_output_tokens = result.usage.as_ref().and_then(|u| u.output_tokens);
                    let usage_cached_input_tokens =
                        result.usage.as_ref().and_then(|u| u.cached_input_tokens);
                    let mut completion_tx = self
                        .begin_executor_transaction(
                            "mediation.complete_with_attribution",
                            format!("mediation.complete_with_attribution:{agent_exec_id}"),
                        )
                        .await?;
                    if work_items::host_interruption_owns_attempt_tx(
                        &mut completion_tx,
                        agent_exec_id,
                    )
                    .await?
                    {
                        completion_tx.commit().await?;
                        return Err(WorkItemRequeued {
                            work_item_id: item.id.clone(),
                            reason: "host_interruption_owns_provider_result",
                        }
                        .into());
                    }
                    if let Some(artifact) = mediation_transcript_artifact.as_ref() {
                        artifacts::insert_tx(&mut completion_tx, artifact).await?;
                    }
                    agent_executions::update_completed_tx(
                        &mut completion_tx,
                        agent_exec_id,
                        result.status.clone(),
                        completed_at,
                    )
                    .await?;
                    agent_executions::update_attempt_attribution_tx(
                        &mut completion_tx,
                        agent_exec_id,
                        usage_cost_cents,
                        usage_input_tokens,
                        usage_output_tokens,
                        usage_cached_input_tokens,
                        mediation_transcript_artifact_id.as_deref(),
                    )
                    .await?;
                    completion_tx.commit().await?;
                    if let Some(artifact) = mediation_transcript_artifact.as_ref() {
                        let _ = self
                            .events
                            .send(domain::events::DomainEvent::ArtifactCreated {
                                run_id: run.id,
                                artifact_id: artifact.id,
                            });
                    }
                    if let Some(med_id) = mediation_record_id.as_deref() {
                        let mut tx = self
                            .begin_executor_transaction(
                                "mediation.agent_execution_completed",
                                format!("mediation.agent_execution_completed:{med_id}"),
                            )
                            .await?;
                        if let Some(mediation) =
                            db::repos::lead_conflict_mediations::find_by_id_tx(&mut tx, med_id)
                                .await?
                        {
                            let conflict = db::repos::workflow_conflicts::find_conflict_by_id_tx(
                                &mut tx,
                                &mediation.conflict_id,
                            )
                            .await?;
                            if result.status == AgentStatus::Completed {
                                let validation_summary =
                                    declared_output_settlement.as_ref().map(|settlement| {
                                        let captured =
                                            build_captured_outputs_from_discovery_decisions(
                                                &declared_outputs,
                                                &settlement.decisions,
                                                &settlement.accepted_payloads,
                                            );
                                        validate_task_outputs(&captured)
                                    });
                                let validation_failed = declared_outputs.is_empty()
                                    || validation_summary
                                        .as_ref()
                                        .is_none_or(|summary| summary.failure_class.is_some());

                                if validation_failed {
                                    let validation_errors_json = serde_json::to_string(
                                        &serde_json::json!({
                                            "error": if declared_outputs.is_empty() {
                                                "lead_resolution_contract_missing"
                                            } else {
                                                "lead_resolution_contract_validation_failed"
                                            },
                                            "summary": validation_summary
                                                .as_ref()
                                                .and_then(|summary| summary.failure_summary.clone()),
                                            "output_results": validation_summary
                                                .as_ref()
                                                .map(|summary| &summary.output_results),
                                        }),
                                    )?;
                                    let _ =
                                        db::repos::lead_conflict_mediations::update_after_lead_output_tx(
                                            &mut tx,
                                            med_id,
                                            "terminal_unverifiable",
                                            Some("lead_output_validation_failed"),
                                            Some("clone_or_manual_fallback"),
                                            None,
                                            None,
                                            None,
                                            Some("Lead output failed LeadResolutionContract validation"),
                                            Some(&validation_errors_json),
                                            None,
                                            completed_at,
                                        )
                                        .await?;
                                    if let Some(conflict) = conflict {
                                        db::repos::workflow_conflicts::transition_conflict_status_tx(
                                            &mut tx,
                                            &conflict.conflict_id,
                                            domain::workflow_conflict::WorkflowConflictStatus::TerminalUnverifiable,
                                            completed_at,
                                            Some(serde_json::json!({
                                                "resolution_kind": "lead_mediation_output_validation_failed",
                                                "action_class": "clone_or_manual_fallback",
                                                "mediation_record_id": med_id,
                                            })),
                                            Some("lead_output_validation_failed".to_string()),
                                            None,
                                        )
                                        .await?;
                                    }
                                } else {
                                    let confirmation_id = mediation
                                        .confirmation_subject_id
                                        .clone()
                                        .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
                                    if mediation.confirmation_subject_id.is_none() {
                                        db::repos::lead_mediation_confirmations::insert_tx(
                                            &mut tx,
                                            &domain::mediation::LeadMediationConfirmation {
                                                id: confirmation_id.clone(),
                                                mediation_record_id: med_id.to_string(),
                                                run_id: mediation.run_id.clone(),
                                                conflict_id: mediation.conflict_id.clone(),
                                                conflict_fingerprint: mediation
                                                    .conflict_fingerprint
                                                    .clone(),
                                                status: domain::mediation::MediationConfirmationStatus::Pending,
                                                suggested_action: Some(
                                                    "confirm_lead_resolution".to_string(),
                                                ),
                                                requested_at: completed_at,
                                                deadline_at: Some(
                                                    completed_at + chrono::Duration::minutes(30),
                                                ),
                                                readback_ref: Some(format!(
                                                    "workflow_conflict.current.lead_mediation:{}",
                                                    med_id
                                                )),
                                                idempotency_scope_key: Some(format!(
                                                    "{}:{}:{}",
                                                    mediation.run_id,
                                                    mediation.conflict_fingerprint,
                                                    med_id
                                                )),
                                                resolved_at: None,
                                                resolved_by_principal_id: None,
                                                resolution_decision: None,
                                                resolution_comment: None,
                                            },
                                        )
                                        .await?;
                                    }
                                    let _ =
                                        db::repos::lead_conflict_mediations::update_after_lead_output_tx(
                                            &mut tx,
                                            med_id,
                                            "operator_confirmation_required",
                                            Some("lead_output_validated"),
                                            None,
                                            Some("confirm_lead_resolution"),
                                            None,
                                            None,
                                            Some("Lead output validated; awaiting operator confirmation"),
                                            None,
                                            Some(&confirmation_id),
                                            completed_at,
                                        )
                                        .await?;
                                    if let Some(conflict) = conflict {
                                        db::repos::workflow_conflicts::update_mediation_pointer_tx(
                                            &mut tx,
                                            &conflict.conflict_id,
                                            &mediation.lead_agent_id,
                                            med_id,
                                            domain::workflow_conflict::WorkflowConflictStatus::OperatorConfirmationRequired,
                                            completed_at,
                                        )
                                        .await?;
                                    }
                                }
                            } else {
                                let _ = db::repos::lead_conflict_mediations::update_after_lead_output_tx(
                                    &mut tx,
                                    med_id,
                                    "terminal_unverifiable",
                                    Some("agent_failed"),
                                    Some("clone_or_manual_fallback"),
                                    None,
                                    None,
                                    None,
                                    Some("Lead mediation agent failed"),
                                    None,
                                    None,
                                    completed_at,
                                )
                                .await?;
                                if let Some(conflict) = conflict {
                                    db::repos::workflow_conflicts::transition_conflict_status_tx(
                                        &mut tx,
                                        &conflict.conflict_id,
                                        domain::workflow_conflict::WorkflowConflictStatus::TerminalUnverifiable,
                                        completed_at,
                                        Some(serde_json::json!({
                                            "resolution_kind": "lead_mediation_agent_failed",
                                            "action_class": "clone_or_manual_fallback",
                                            "mediation_record_id": med_id,
                                        })),
                                        Some("lead_mediation_agent_failed".to_string()),
                                        None,
                                    )
                                    .await?;
                                }
                            }

                            // OPS-001 (P017 R2 audit): emit one
                            // `lead_mediation_attempt_total` per mediation-owned
                            // execution completion, labeled by per-attempt result.
                            // Attempt number is the durable count of mediation-owned
                            // executions for this mediation observed before this row
                            // was committed (so this completion is attempt N+1).
                            let attempt_number = sqlx::query_scalar::<_, i64>(
                                "SELECT COUNT(*) FROM agent_executions
                                 WHERE owner_kind = 'lead_conflict_mediation'
                                   AND lead_mediation_record_id = ?",
                            )
                            .bind(med_id)
                            .fetch_one(&mut **tx)
                            .await
                            .unwrap_or(1);
                            let attempt_result = match result.status {
                                AgentStatus::Completed => {
                                    // Distinguishing happy path vs validation failure
                                    // requires re-reading the just-written status.
                                    match db::repos::lead_conflict_mediations::find_by_id_tx(
                                        &mut tx, med_id,
                                    )
                                    .await
                                    {
                                        Ok(Some(med)) => match med.settlement_result.as_deref() {
                                            Some("lead_output_validation_failed") => {
                                                "lead_output_validation_failed"
                                            }
                                            Some("lead_output_validated") => {
                                                "validated_awaiting_confirmation"
                                            }
                                            _ => "other",
                                        },
                                        _ => "other",
                                    }
                                }
                                AgentStatus::Failed => "agent_failed",
                                AgentStatus::Cancelled => "cancelled",
                                _ => "other",
                            };
                            let _ =
                                db::repos::workflow_conflicts::record_lead_mediation_attempt_tx(
                                    &mut tx,
                                    &mediation.run_id,
                                    Some(&mediation.conflict_id),
                                    med_id,
                                    &mediation.lead_agent_id,
                                    attempt_result,
                                    attempt_number,
                                    completed_at,
                                )
                                .await;
                        }
                        tx.commit().await?;
                    }
                    projections::rebuild_all_for_run(&self.pool, run_id).await?;
                    return Ok(());
                }
                let stage_execution_id = stage_execution_id.ok_or_else(|| {
                    anyhow::anyhow!("Stage-owned execution requires stage_execution_id")
                })?;
                let mut persisted_paths = std::collections::HashSet::new();
                let mut persisted_artifacts = Vec::new();
                let artifact_claim_key = preclaimed_start
                    .as_ref()
                    .map(|claimed| claimed.artifact_claim_key.clone())
                    .unwrap_or_else(|| ArtifactSourceGenerationClaimKey {
                        run_id,
                        owner_kind: domain::mediation::OwnerKind::StageExecution,
                        owner_id: stage_execution_id.to_string(),
                        stage_execution_id: Some(stage_execution_id),
                        agent_execution_id: agent_exec_id,
                        source_work_item_id: item.id.clone(),
                    });
                // Prefer the policy decision's generation id when available,
                // because reconciliation updated the DB claim to match it.
                // The claimed.session_generation_id may be stale (a random UUID
                // from pre-claim time that doesn't match the real session).
                let source_session_generation_id = policy_decision
                    .as_ref()
                    .map(|decision| decision.generation.id.as_str())
                    .or_else(|| {
                        preclaimed_start
                            .as_ref()
                            .and_then(|claimed| claimed.session_generation_id.as_deref())
                    });
                let transcript_artifact = self
                    .persist_transcript_artifact_if_present(
                        &run,
                        &stage_id,
                        &agent_id,
                        &provider,
                        model.clone(),
                        agent_exec_id,
                        completed_at,
                        result.transcript_text.as_deref(),
                    )
                    .await?;
                let _transcript_exists = transcript_artifact.is_some();
                if let Some(artifact) = transcript_artifact.as_ref() {
                    persisted_artifacts.push(artifact.clone());
                }

                if let Some(settlement) = declared_output_settlement.as_mut() {
                    if settlement.decisions.iter().any(|decision| {
                        decision.output_name == "run_report" && decision.is_accepted()
                    }) {
                        let fields = crate::run_carry_forward::readback::report_fields(
                            &self.pool,
                            run_id,
                            self.continuation_readback,
                        )
                        .await?;
                        stamp_carry_forward_report(settlement, &fields, &expected_outputs)?;
                    }
                }
                let captured_declared_outputs = declared_output_settlement
                    .as_ref()
                    .map(|settlement| {
                        build_captured_outputs_from_discovery_decisions(
                            &declared_outputs,
                            &settlement.decisions,
                            &settlement.accepted_payloads,
                        )
                    })
                    .unwrap_or_default();
                let mut validation_summary_override = if captured_declared_outputs.is_empty() {
                    None
                } else {
                    Some(
                        self.validate_task_outputs_with_conflict_resolution_context(
                            run_id,
                            &stage_id,
                            &agent_id,
                            &captured_declared_outputs,
                        )
                        .await?,
                    )
                };
                if let Some(summary) = validation_summary_override.as_mut() {
                    classify_malformed_chainworks_output_when_capture_exists(
                        summary,
                        &result.completion_text_capture,
                        result.transcript_text.as_deref(),
                        &result.discovered_artifacts,
                        &declared_outputs,
                    );
                    enforce_changed_files_manifest_evidence_status(
                        summary,
                        changed_files_manifest_status.as_ref(),
                    );
                    if let Some(settlement) = declared_output_settlement.as_ref() {
                        enforce_generated_run_state_status(summary, settlement);
                    }
                }
                if let (Some(settlement), Some(validation_summary)) = (
                    declared_output_settlement.as_ref(),
                    validation_summary_override.as_ref(),
                ) {
                    materialize_validated_discovery_decisions(
                        &declared_outputs,
                        settlement,
                        validation_summary,
                        Some(&trusted_output_root_for_run(&run)),
                    )?;
                }

                let mut declared_artifacts = self.prepare_declared_output_artifacts(
                    &declared_outputs,
                    declared_output_settlement
                        .as_ref()
                        .map(|settlement| settlement.decisions.as_slice()),
                    &run.workspace_root,
                    run_id,
                    &stage_id,
                    &agent_id,
                    &provider,
                    model.clone(),
                    completed_at,
                    &mut persisted_paths,
                )?;
                // P017 R5 / API-003: stamp the direct execution-attempt FK
                // on every declared output artifact so MCP/GraphQL
                // `execution_attempts.artifacts` can attribute outputs
                // per attempt without falling back to `agent_id`
                // correlation. Required for cross-retry isolation under
                // mediation-owned executions; harmless for stage-owned.
                for artifact in declared_artifacts.iter_mut() {
                    artifact.agent_execution_id = Some(agent_exec_id.to_string());
                }
                persisted_artifacts.extend(declared_artifacts.clone());

                let undeclared_artifacts = self
                    .persist_undeclared_envelope_artifacts(
                        &run,
                        &declared_outputs,
                        &result.discovered_artifacts,
                        &stage_id,
                        &agent_id,
                        &provider,
                        model.clone(),
                        completed_at,
                    )
                    .await?;
                persisted_artifacts.extend(undeclared_artifacts);

                let supplemental_meta_root_artifact_paths =
                    bounded_meta_root_artifact_paths(run.chainworks_meta_root.as_deref());
                let supplemental_meta_root_discovery =
                    (!supplemental_meta_root_artifact_paths.root_path.is_empty()
                        || !supplemental_meta_root_artifact_paths.warnings.is_empty())
                    .then_some(supplemental_meta_root_artifact_paths.clone());
                for path in result
                    .artifact_paths
                    .iter()
                    .chain(supplemental_meta_root_artifact_paths.artifact_paths.iter())
                {
                    if persisted_paths.contains(path)
                        || std::fs::canonicalize(path).ok().is_some_and(|canonical| {
                            persisted_paths.contains(canonical.to_string_lossy().as_ref())
                        })
                    {
                        continue;
                    }
                    if let Some(artifact) = self
                        .persist_generic_artifact(
                            path,
                            run_id,
                            &stage_id,
                            &agent_id,
                            &provider,
                            model.clone(),
                            completed_at,
                        )
                        .await?
                    {
                        persisted_paths.insert(path.clone());
                        persisted_artifacts.push(artifact);
                    }
                }

                let (
                    acp_cap_validation_sample_size,
                    acp_cap_validation_p90_output_bytes,
                    acp_cap_validation_p90_aggregate_bytes,
                ) = load_p053_cap_validation_metrics(&run.workspace_root);
                let discovery_diagnostics = declared_output_settlement.as_ref().map(|settlement| {
                    discovery_diagnostics_for_execution_result(
                        agent_exec_id,
                        &settlement.decisions,
                        &result.pre_prompt_expected_outputs,
                        supplemental_meta_root_discovery.clone(),
                        ExecutionDiscoveryMetrics {
                            acp_pre_initialize_local_latency_ms: result
                                .acp_pre_initialize_local_latency_ms,
                            acp_initialize_latency_ms: result.acp_initialize_latency_ms,
                            acp_session_new_latency_ms: result.acp_session_new_latency_ms,
                            acp_prompt_duration_ms: result.acp_prompt_duration_ms,
                            acp_pre_prompt_metadata_latency_ms: result
                                .acp_pre_prompt_metadata_latency_ms,
                            acp_pre_prompt_metadata_timeout: result.acp_pre_prompt_metadata_timeout,
                            acp_pre_prompt_metadata_digest_bytes: result
                                .acp_pre_prompt_metadata_digest_bytes,
                            acp_expected_output_spec_count: expected_outputs.len(),
                            acp_control_plane_manifest_latency_ms,
                            acp_git_changed_files_latency_ms,
                            acp_git_manifest_status: acp_git_manifest_status.clone(),
                            acp_exact_output_acceptance_latency_ms,
                            acp_exact_output_acceptance_timeout: false,
                            acp_exact_output_aggregate_bytes: settlement.accepted_aggregate_bytes,
                            acp_exact_output_aggregate_cap_hit: settlement.aggregate_cap_hit,
                            acp_legacy_broad_discovery_policy: legacy_broad_discovery_policy_name(
                                legacy_broad_discovery_policy.clone(),
                            ),
                            acp_legacy_broad_discovery_used: legacy_broad_discovery_policy
                                .allows_broad_discovery(),
                            acp_discovery_override_status: discovery_override_status.clone(),
                            acp_legacy_broad_discovery_truncation_reason:
                                legacy_broad_discovery_truncation_reason(
                                    result.legacy_broad_discovery_snapshot.as_ref(),
                                ),
                            acp_resume_discovery_warning: acp_resume_discovery_warning.clone(),
                            acp_cap_validation_sample_size,
                            acp_cap_validation_p90_output_bytes,
                            acp_cap_validation_p90_aggregate_bytes,
                        },
                        completed_at,
                    )
                });
                let import_result = self
                    .import_declared_contract_outputs(
                        &declared_outputs,
                        &captured_declared_outputs,
                        &persisted_artifacts,
                        &declared_artifacts,
                        stage_execution_id,
                        agent_exec_id,
                        &item.id,
                        &artifact_claim_key,
                        source_session_generation_id,
                        result.status.clone(),
                        observed_failure_classification_for_execution_result(
                            &result.status,
                            result.transcript_text.as_deref(),
                        ),
                        result.close_diagnostic.as_ref(),
                        result.runtime_receipt.as_ref(),
                        result.runtime_tool_path_preflight_json.as_deref(),
                        discovery_diagnostics.as_ref(),
                        &stage_degraded_output_policy,
                        validation_summary_override,
                        p079_repair_succeeded,
                        completed_at,
                    )
                    .await?;
                let validation_summary = import_result.validation_summary;
                let final_agent_status = import_result.final_agent_status;
                let _degraded_outputs_satisfy_stage = import_result.degraded_outputs_satisfy_stage;
                // SEC-P079-SETTLEMENT-002: terminal P079 "recovered" settle runs AFTER CAS.
                // If the CAS rejected outputs (IgnoredLateOutputs), settle as blocked/ignored
                // rather than recovered so P079 evidence never claims recovery when artifact
                // truth was not accepted. Uses _outer vars hoisted out of the nested repair block.
                if p079_repair_materialized_outer {
                    if let Some(ref attempt_id) = p079_repair_attempt_id_outer {
                        let p079_post_now = chrono::Utc::now().to_rfc3339();
                        let cas_rejected = import_result.output_settlement
                            == domain::agent::AgentOutputSettlement::IgnoredLateOutputs;
                        // REL-r2-1: status update and lease settlement MUST be atomic.
                        if p079_repair_lease_inserted_outer {
                            if let Some(ref lease_key) = p079_repair_lease_key_outer {
                                let (
                                    ev_status,
                                    ev_pres,
                                    ev_action,
                                    ev_final_settlement,
                                    lease_result,
                                ) = if cas_rejected {
                                    (
                                        "blocked",
                                        "blocked",
                                        "manual_investigation",
                                        Some("ignored_late_outputs"),
                                        "failed_transport",
                                    )
                                } else {
                                    (
                                        "recovered",
                                        "recovered",
                                        "continue",
                                        Some(p079_recovered_final_settlement_outer),
                                        "accepted",
                                    )
                                };
                                if let Err(e) = ocr_repo::settle_terminal_event_and_lease(
                                    &self.pool,
                                    attempt_id,
                                    lease_key,
                                    ev_status,
                                    ev_pres,
                                    ev_action,
                                    ev_final_settlement,
                                    lease_result,
                                    &p079_post_now,
                                )
                                .await
                                {
                                    error!(
                                        repair_attempt_id = %attempt_id,
                                        lease_key = %lease_key,
                                        cas_rejected,
                                        error = %e,
                                        "P079: post-CAS terminal settle failed; evidence may be stale"
                                    );
                                }
                            }
                        } else {
                            let (ev_status, ev_pres, ev_action, ev_final_settlement) =
                                if cas_rejected {
                                    (
                                        "blocked",
                                        "blocked",
                                        "manual_investigation",
                                        Some("ignored_late_outputs"),
                                    )
                                } else {
                                    (
                                        "recovered",
                                        "recovered",
                                        "continue",
                                        Some(p079_recovered_final_settlement_outer),
                                    )
                                };
                            if let Err(e) = ocr_repo::update_repair_event_status(
                                &self.pool,
                                attempt_id,
                                ev_status,
                                ev_pres,
                                ev_action,
                                ev_final_settlement,
                                &p079_post_now,
                            )
                            .await
                            {
                                error!(
                                    repair_attempt_id = %attempt_id,
                                    cas_rejected,
                                    error = %e,
                                    "P079: post-CAS terminal status update failed; evidence may be stale"
                                );
                            }
                        }
                    }
                }
                if let Some(capture) = result.provider_session_store_capture.as_ref() {
                    let preserve_failure = final_agent_status == AgentStatus::Failed;
                    let archive_context = ProviderSessionStoreArchiveContext {
                        provider: provider.clone(),
                        run_id: run_id.to_string(),
                        stage_id: stage_id.clone(),
                        agent_id: agent_id.clone(),
                        agent_execution_id: Some(agent_exec_id.to_string()),
                        session_generation_id: source_session_generation_id.map(str::to_string),
                        provider_session_id: result.provider_session_id.clone().or_else(|| {
                            result
                                .runtime_receipt
                                .as_ref()
                                .and_then(|receipt| receipt.provider_session_id.clone())
                        }),
                        failure_kind: if preserve_failure {
                            final_agent_status.to_string()
                        } else {
                            "completed".to_string()
                        },
                    };
                    if let Err(error) = finalize_provider_session_store_capture(
                        capture,
                        preserve_failure,
                        &archive_context,
                    ) {
                        warn!(
                            agent_execution_id = %agent_exec_id,
                            stage_execution_id = %stage_execution_id,
                            error = %error,
                            "Failed to finalize provider session-store capture"
                        );
                    }
                }

                if p088_code_writer_completion_candidate {
                    if let Err(error) = persist_p088_code_writer_completion_receipt(
                        &self.pool,
                        &run.artifact_root,
                        run_id,
                        stage_execution_id,
                        &stage_id,
                        agent_exec_id,
                        result.session_generation_id.as_deref(),
                        &provider,
                        model.as_deref(),
                        &p088_pre_original_fingerprint,
                        &p088_post_original_fingerprint,
                        p088_pre_original_fingerprint_path.as_deref(),
                        p088_post_original_fingerprint_path.as_deref(),
                        declared_output_settlement.as_ref(),
                        validation_summary.as_ref(),
                        &result.completion_text_capture,
                        p088_completion_repair_text_capture.as_ref(),
                        result.runtime_receipt.as_ref(),
                        p088_completion_repair_runtime_receipt.as_ref(),
                        p088_completion_repair_runtime_prompt_receipt.as_ref(),
                        p090_staged_repair_materialization,
                        result.runtime_tool_path_preflight_json.clone(),
                        p088_completion_turn_attempted,
                        output_contract_repair_turn_count,
                        p088_operator_retry_completion_recovery,
                        p088_completion_turn_result.as_deref(),
                        result.transcript_text.as_deref(),
                        transcript_artifact
                            .as_ref()
                            .map(|artifact| artifact.file_path.as_str()),
                        completed_at,
                    )
                    .await
                    {
                        warn!(
                            run_id = %run_id,
                            stage_id = %stage_id,
                            agent_id = %agent_id,
                            agent_execution_id = %agent_exec_id,
                            error = %error,
                            "Failed to persist P088 code writer completion receipt"
                        );
                    }
                }

                if let Some(summary) = validation_summary {
                    if summary.failure_class.is_some() {
                        let mut validation_failure_record = build_validation_failure_record(
                            domain::ids::ArtifactId::new(),
                            run_id,
                            stage_id.clone(),
                            stage_execution_id,
                            agent_id.clone(),
                            agent_exec_id,
                            summary,
                            persisted_artifacts
                                .iter()
                                .any(|artifact| artifact.name.contains("receipt")),
                            std::path::Path::new(&format!(
                                "{}/.chainworks/acp-stderr.log",
                                run.workspace_root
                            ))
                            .exists(),
                        )?;
                        if validation_failure_is_malformed_chainworks_output(
                            &validation_failure_record,
                        ) {
                            if let Ok(Some(paths)) = persist_p088_completion_text_artifacts(
                                &run.artifact_root,
                                agent_exec_id,
                                "validation_failure",
                                0,
                                &result.completion_text_capture,
                            )
                            .await
                            {
                                if let Some(redacted_path) = paths.redacted_path {
                                    validation_failure_record
                                        .diagnostic_artifact_paths
                                        .push(redacted_path);
                                }
                                if let Some(storage_error) = paths.storage_error {
                                    validation_failure_record
                                        .diagnostic_artifact_paths
                                        .push(format!("storage_error:{storage_error}"));
                                }
                            }
                        }
                        let validation_failure_json =
                            serde_json::to_string_pretty(&validation_failure_record)?;
                        stages::update_validation_failure_json(
                            &self.pool,
                            stage_execution_id,
                            &validation_failure_json,
                        )
                        .await?;
                        let validation_artifact = self
                            .persist_validation_failure_artifact(
                                &run,
                                &stage_id,
                                &agent_id,
                                &provider,
                                model.clone(),
                                agent_exec_id,
                                stage_execution_id,
                                validation_failure_record,
                            )
                            .await?;
                        persisted_artifacts.push(validation_artifact);
                    }
                }

                self.maybe_admit_p086_lead_auto_continuation(
                    &run,
                    agent_exec_id,
                    &persisted_artifacts,
                )
                .await?;

                self.close_transient_invocation_session_after_settlement(
                    policy_decision.as_ref(),
                    completed_at,
                )
                .await;

                if final_agent_status == AgentStatus::Failed {
                    crate::recovery::persist_failed_stage_recovery_snapshot(
                        &self.pool,
                        stage_execution_id,
                        completed_at,
                    )
                    .await?;
                    let evidence_artifact =
                        crate::evidence::build_and_persist_failed_stage_evidence(
                            &self.pool,
                            crate::evidence::FailedStageEvidenceInput {
                                run: &run,
                                stage_id: &stage_id,
                                stage_execution_id,
                                agent_id: &agent_id,
                                agent_execution_id: agent_exec_id,
                                provider: &provider,
                                model: model.clone(),
                                failed_at: completed_at,
                                db_writer: Some(self.db_writer.as_ref()),
                            },
                        )
                        .await?;
                    let _ = self
                        .events
                        .send(domain::events::DomainEvent::ArtifactCreated {
                            run_id,
                            artifact_id: evidence_artifact.id,
                        });
                }

                // Normalize artifacts: copy from artifact_root to canonical
                // workspace paths defined in the YAML artifacts map.
                // This ensures transition conditions always find files at
                // the expected location regardless of where the agent wrote them.
                if let (Some(wf_path), Some(ac_path)) =
                    (&run.workflow_yaml_path, &run.agent_catalog_yaml_path)
                {
                    if let Ok(plan) = workflow::compiler::compile(wf_path, ac_path) {
                        normalize_artifacts(
                            &run.artifact_root,
                            &run.workspace_root,
                            run_id,
                            &plan.artifact_paths,
                            run.chainworks_meta_root.as_deref(),
                        );
                    }
                }

                // If this is a multi-task stage (fan-out), don't settle the stage
                // here — let the orchestrator settle after ALL tasks complete.
                // Only settle for single-task stages (backward compat).
                let total_tasks = payload["total_tasks"].as_u64().unwrap_or(1);

                // Settle the stage based on ACP result status.
                let settlement_kind = match final_agent_status {
                    domain::agent::AgentStatus::Completed => {
                        domain::stage::StageSettlementKind::Completed
                    }
                    domain::agent::AgentStatus::Failed => {
                        domain::stage::StageSettlementKind::Failed
                    }
                    _ => domain::stage::StageSettlementKind::Failed,
                };
                let settled_stage_status = match settlement_kind {
                    domain::stage::StageSettlementKind::Completed => {
                        domain::stage::StageStatus::Completed
                    }
                    domain::stage::StageSettlementKind::Failed => {
                        domain::stage::StageStatus::Failed
                    }
                    domain::stage::StageSettlementKind::Skipped => {
                        domain::stage::StageStatus::Skipped
                    }
                };
                if total_tasks <= 1 {
                    // Single-task stage: settle immediately (original behavior).
                    stages::settle(
                        &self.pool,
                        stage_execution_id,
                        settlement_kind,
                        completed_at,
                    )
                    .await?;
                    let _ = self
                        .events
                        .send(domain::events::DomainEvent::StageStatusChanged {
                            run_id,
                            stage_execution_id,
                            status: settled_stage_status,
                        });
                }
                // Multi-task stage: the orchestrator will settle after all
                // tasks complete (checked via work item completion count).

                // Rebuild projections so northbound reads reflect latest state.
                projections::rebuild_all_for_run(&self.pool, run_id).await?;

                // Re-evaluate the run.
                self.work_queue
                    .enqueue(
                        WorkItemKind::AdvanceRun,
                        Some(run_id),
                        None,
                        serde_json::json!({ "run_id": run_id.to_string() }),
                    )
                    .await?;

                info!(
                    run_id = %run_id,
                    stage_id = %stage_id,
                    status = ?final_agent_status,
                    "InvokeAgent completed"
                );
            }

            WorkItemKind::StartupRepair => {
                let coordinator = DurableEffectCoordinator::new(
                    self.pool.clone(),
                    format!("startup-repair-{}", uuid::Uuid::new_v4()),
                );
                let transitioned = coordinator.watchdog_pass().await?;
                if transitioned > 0 {
                    warn!(
                        transitioned,
                        "P078 startup repair moved expired side effects to needs_reconciliation"
                    );
                }
                let recovery = RecoveryService::new_with_db_writer_and_acp(
                    self.pool.clone(),
                    self.work_queue.clone(),
                    self.events.clone(),
                    self.db_writer.clone(),
                    self.acp.clone(),
                );
                recovery.run_startup_repair().await?;
            }

            WorkItemKind::TriggerNextStage => {
                let run_id = self.extract_run_id(&item)?;
                run_unresolved_effects_preflight(&self.pool, &run_id, "trigger_next_stage").await?;
                self.orchestrator.advance_run(run_id).await?;
                self.backfill_delivery_receipt_if_eligible(run_id).await?;
            }

            WorkItemKind::SettleStage => {
                let run_id = self.extract_run_id(&item)?;
                run_unresolved_effects_preflight(&self.pool, &run_id, "settle_stage").await?;
                self.orchestrator.advance_run(run_id).await?;
                self.backfill_delivery_receipt_if_eligible(run_id).await?;
            }

            WorkItemKind::RebuildProjection => {
                let run_id = self.extract_run_id(&item)?;
                projections::rebuild_all_for_run(&self.pool, run_id).await?;
                info!(run_id = %run_id, "RebuildProjection complete");
            }

            WorkItemKind::StewardAnalysis => {
                let payload: serde_json::Value = serde_json::from_str(&item.payload_json)?;
                let reason = payload["reason"].as_str().unwrap_or("manual").to_string();
                let artifact_base = payload["artifact_base"]
                    .as_str()
                    .map(PathBuf::from)
                    .or_else(|| {
                        std::env::var("CHAINWORKS_META_ROOT")
                            .ok()
                            .map(PathBuf::from)
                    })
                    .unwrap_or_else(|| PathBuf::from(".chainworks"));
                let runtime_inputs = self
                    .steward_runtime_inputs
                    .as_ref()
                    .ok_or_else(|| anyhow::anyhow!("Steward runtime inputs are not configured"))?;
                let steward_agent_executor = BackgroundStewardAgentExecutor {
                    acp: self.acp.clone(),
                    runtime_inputs: runtime_inputs.clone(),
                };
                crate::steward::service::run_steward_analysis_with_executor(
                    &self.pool,
                    runtime_inputs,
                    crate::steward::StewardAnalysisRequest {
                        reason,
                        artifact_base,
                    },
                    Some(&steward_agent_executor),
                )
                .await?;
            }

            WorkItemKind::PrepareRunContinuation => {
                anyhow::bail!("run continuation preparation requires its dedicated lane");
            }
            WorkItemKind::ProcessContinuation => {
                let continuation_id = {
                    let payload: serde_json::Value =
                        serde_json::from_str(&item.payload_json).unwrap_or_default();
                    payload["continuation_id"]
                        .as_str()
                        .unwrap_or("")
                        .to_string()
                };
                if continuation_id.is_empty() {
                    warn!(work_item_id = %item.id, "ProcessContinuation: missing continuation_id");
                } else if let Err(err) = self.run_continuation_worker(&continuation_id).await {
                    warn!(
                        continuation_id = %continuation_id,
                        error = %err,
                        "P086 continuation worker failed; settling row to failed"
                    );
                    let _ = db::repos::agent_work_continuations::update_continuation_status(
                        &self.pool,
                        &continuation_id,
                        "failed",
                        Some("worker_error"),
                    )
                    .await;
                }
            }
        }

        Ok(())
    }

    fn extract_run_id(&self, item: &WorkItem) -> Result<RunId> {
        item.run_id
            .ok_or_else(|| anyhow::anyhow!("Work item {} has no run_id", item.id))
    }

    fn is_release_agent(&self, agent_id: &str) -> bool {
        matches!(
            agent_id,
            "commit_and_push_to_github" | "build_archive_and_push_connect"
        )
    }

    async fn load_delivery_configuration(
        &self,
        run: &domain::run::Run,
    ) -> Result<DeliveryConfiguration> {
        let json = run
            .delivery_configuration_json
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("Release agent requires delivery_configuration_json"))?;
        serde_json::from_str(json)
            .map_err(|e| anyhow::anyhow!("Invalid delivery_configuration_json: {}", e))
    }

    fn prepare_declared_output_artifacts(
        &self,
        declared_outputs: &[DeclaredOutput],
        discovery_decisions: Option<&[OutputDiscoveryDecision]>,
        workspace_root: &str,
        run_id: RunId,
        stage_id: &str,
        agent_id: &str,
        provider: &str,
        model: Option<String>,
        created_at: chrono::DateTime<chrono::Utc>,
        persisted_paths: &mut std::collections::HashSet<String>,
    ) -> Result<Vec<domain::artifact::Artifact>> {
        let mut artifacts_out = Vec::new();
        for declared in declared_outputs {
            if discovery_decisions.is_some_and(|decisions| {
                decisions.iter().any(|decision| {
                    decision.output_name == "run_state"
                        && decision.output_name == declared.output_name
                        && decision.target_path == declared.target_path
                        && decision.generated_by.as_deref() == Some("control_plane")
                })
            }) {
                // It is an exported DB projection, not an agent-authored artifact
                // generation. Also exclude it from supplemental filesystem import.
                persisted_paths.insert(declared.target_path.clone());
                if let Ok(canonical) = std::fs::canonicalize(&declared.target_path) {
                    persisted_paths.insert(canonical.to_string_lossy().into_owned());
                }
                continue;
            }
            let default_contract_id = format!("{}.output", provider);
            if declared_output_has_accepted_discovery_decision(
                discovery_decisions,
                &declared.output_name,
                domain::discovery::ExpectedOutputRole::Machine,
            ) {
                if let Some(artifact) = self.prepare_artifact_if_present(
                    &declared.target_path,
                    run_id,
                    stage_id,
                    agent_id,
                    declared_machine_artifact_name(declared),
                    declared
                        .schema
                        .as_ref()
                        .map(|schema| schema.contract_id.as_str())
                        .unwrap_or(default_contract_id.as_str()),
                    artifact_format_for_machine_output(declared.schema.as_ref()),
                    provider,
                    model.clone(),
                    None,
                    workspace_root,
                    created_at,
                )? {
                    persisted_paths.insert(declared.target_path.clone());
                    artifacts_out.push(artifact);
                }
            }

            if let (Some(companion_name), Some(companion_path), Some(schema)) = (
                declared.companion_output_name.as_deref(),
                declared.companion_path.as_deref(),
                declared.schema.as_ref(),
            ) {
                if declared_output_has_accepted_discovery_decision(
                    discovery_decisions,
                    companion_name,
                    domain::discovery::ExpectedOutputRole::Companion,
                ) {
                    if let Some(artifact) = self.prepare_artifact_if_present(
                        companion_path,
                        run_id,
                        stage_id,
                        agent_id,
                        companion_name,
                        &schema.contract_id,
                        artifact_format_for_companion_output(schema),
                        provider,
                        model.clone(),
                        None,
                        workspace_root,
                        created_at,
                    )? {
                        persisted_paths.insert(companion_path.to_string());
                        artifacts_out.push(artifact);
                    }
                }
            }
        }
        Ok(artifacts_out)
    }

    pub async fn p082_import_declared_contract_outputs_for_regression(
        &self,
        declared_outputs: &[DeclaredOutput],
        captured_outputs: &[CapturedOutput],
        workspace_root: &str,
        run_id: RunId,
        stage_id: &str,
        agent_id: &str,
        provider: &str,
        model: Option<&str>,
        stage_execution_id: domain::ids::StageExecutionId,
        agent_exec_id: domain::ids::AgentExecutionId,
        work_item_id: &str,
        artifact_claim_key: &ArtifactSourceGenerationClaimKey,
        session_generation_id: Option<&str>,
        result_status: AgentStatus,
        completed_at: chrono::DateTime<chrono::Utc>,
    ) -> Result<()> {
        let mut persisted_paths = std::collections::HashSet::new();
        let mut declared_artifacts = self.prepare_declared_output_artifacts(
            declared_outputs,
            None,
            workspace_root,
            run_id,
            stage_id,
            agent_id,
            provider,
            model.map(str::to_string),
            completed_at,
            &mut persisted_paths,
        )?;
        for artifact in &mut declared_artifacts {
            artifact.agent_execution_id = Some(agent_exec_id.to_string());
        }

        self.import_declared_contract_outputs(
            declared_outputs,
            captured_outputs,
            &declared_artifacts,
            &declared_artifacts,
            stage_execution_id,
            agent_exec_id,
            work_item_id,
            artifact_claim_key,
            session_generation_id,
            result_status,
            None,
            None,
            None,
            None,
            None,
            &workflow::plan::DegradedOutputPolicy::default(),
            None,
            false,
            completed_at,
        )
        .await?;
        Ok(())
    }

    async fn import_declared_contract_outputs(
        &self,
        declared_outputs: &[DeclaredOutput],
        captured_outputs: &[CapturedOutput],
        persisted_artifacts: &[Artifact],
        declared_artifacts_to_insert: &[Artifact],
        stage_execution_id: domain::ids::StageExecutionId,
        agent_exec_id: domain::ids::AgentExecutionId,
        work_item_id: &str,
        artifact_claim_key: &ArtifactSourceGenerationClaimKey,
        session_generation_id: Option<&str>,
        result_status: AgentStatus,
        observed_failure_classification: Option<RuntimeFailureClassification>,
        close_diagnostic: Option<&acp::AcpCloseDiagnostic>,
        runtime_receipt: Option<&acp::AcpRuntimeReceipt>,
        runtime_tool_path_preflight_json: Option<&str>,
        discovery_diagnostics: Option<&AgentExecutionDiscoveryDiagnostics>,
        stage_degraded_output_policy: &workflow::plan::DegradedOutputPolicy,
        validation_summary_override: Option<TaskValidationSummary>,
        p079_repair_succeeded: bool,
        completed_at: chrono::DateTime<chrono::Utc>,
    ) -> Result<DeclaredContractImportResult> {
        let validation_summary = validation_summary_override.or_else(|| {
            (!declared_outputs.is_empty()).then(|| validate_task_outputs(captured_outputs))
        });
        let validation_failed = validation_summary
            .as_ref()
            .and_then(|summary| summary.failure_class.as_ref())
            .is_some();
        let mut runtime_facts = runtime_facts_for_execution_result(
            agent_exec_id,
            result_status.clone(),
            validation_summary.as_ref(),
            observed_failure_classification,
            completed_at,
            close_diagnostic,
            runtime_receipt,
            runtime_tool_path_preflight_json,
        );
        // P079: upgrade generic ValidOutputsFromCompletedExecution to the typed
        // ValidOutputsFromRepair when the P079 same-session repair turn was the source
        // of the valid outputs. This distinguishes repair-sourced settlements from
        // normal first-turn settlements in readback, reports, and the repair test gate.
        if p079_repair_succeeded
            && runtime_facts.output_settlement
                == AgentOutputSettlement::ValidOutputsFromCompletedExecution
        {
            runtime_facts.output_settlement = AgentOutputSettlement::ValidOutputsFromRepair;
        }
        let policy_failure_kind = runtime_facts
            .failure_kind
            .as_ref()
            .map(ToString::to_string)
            .unwrap_or_else(|| AgentFailureKind::Unknown.to_string());
        let degraded_outputs_satisfy_stage = result_status == AgentStatus::Failed
            && validation_summary.as_ref().is_some_and(|summary| {
                degraded_policy_allows_valid_failed_outputs(
                    stage_degraded_output_policy,
                    summary,
                    &policy_failure_kind,
                )
            });
        let final_agent_status = if result_status == AgentStatus::Completed && !validation_failed {
            AgentStatus::Completed
        } else {
            AgentStatus::Failed
        };
        let activate_valid_outputs =
            final_agent_status == AgentStatus::Completed || degraded_outputs_satisfy_stage;
        let source_session_generation_id = session_generation_id.unwrap_or("");
        let mut prepared_imports = Vec::new();
        for declared in declared_outputs {
            let Some(schema) = declared.schema.as_ref() else {
                continue;
            };
            if !known_contract_id(&schema.contract_id)
                || schema.contract_id == "run_state_projection_v1"
            {
                if schema.contract_id == "run_state_projection_v1" {
                    if let Some(artifact) = persisted_artifacts.iter().find(|artifact| {
                        artifact.contract_id == schema.contract_id
                            && artifact.file_path == declared.target_path
                            && artifact.name == declared_machine_artifact_name(declared)
                    }) {
                        let generation_input = ActiveArtifactGenerationInput {
                            run_id: artifact_claim_key.run_id,
                            artifact_id: artifact.id,
                            contract_id: schema.contract_id.clone(),
                            canonical_path: declared_machine_artifact_name(declared).to_string(),
                            raw_path: declared.target_path.clone(),
                            raw_status: "superseded_advisory".to_string(),
                            generation_id: format!("{}:{}", agent_exec_id, artifact.id),
                            source_agent_execution_id: Some(agent_exec_id.to_string()),
                            source_stage_execution_id: Some(stage_execution_id.to_string()),
                            source_session_generation_id: session_generation_id.map(str::to_string),
                            source_work_item_id: Some(work_item_id.to_string()),
                            supersedes_generation_id: None,
                            output_settlement: AgentOutputSettlement::None,
                            partial: false,
                            warnings: vec![
                                "agent-authored state/run-state.json is advisory only; sqlite projection remains canonical"
                                    .to_string(),
                            ],
                        };
                        prepared_imports.push(PreparedDeclaredContractImport::RunStateAdvisory(
                            generation_input,
                        ));
                    }
                }
                continue;
            }
            let Some(artifact) = persisted_artifacts.iter().find(|artifact| {
                artifact.contract_id == schema.contract_id
                    && artifact.file_path == declared.target_path
                    && artifact.name == declared_machine_artifact_name(declared)
            }) else {
                continue;
            };

            let output_result = validation_summary.as_ref().and_then(|summary| {
                summary
                    .output_results
                    .iter()
                    .find(|result| result.output_name == declared.output_name)
            });
            let output_valid = output_result.is_some_and(|result| {
                result.status == domain::validation::ValidationStatus::Passed
            });
            let raw_status = if output_valid && activate_valid_outputs {
                extract_contract_status_from_file(&schema.contract_id, &declared.target_path)?
                    .unwrap_or_else(|| "unknown".to_string())
            } else {
                "invalid".to_string()
            };
            let mut warnings = Vec::new();
            if output_valid && !activate_valid_outputs {
                warnings.push(
                    "valid declared output was not promoted because the execution settlement does not allow it"
                        .to_string(),
                );
            }
            if !output_valid {
                warnings.push(
                    output_result
                        .and_then(|result| result.validation_error.clone())
                        .unwrap_or_else(|| "declared output failed validation".to_string()),
                );
            }

            let generation_input = ActiveArtifactGenerationInput {
                run_id: artifact_claim_key.run_id,
                artifact_id: artifact.id,
                contract_id: schema.contract_id.clone(),
                canonical_path: declared_machine_artifact_name(declared).to_string(),
                raw_path: declared.target_path.clone(),
                raw_status,
                generation_id: format!("{}:{}", agent_exec_id, artifact.id),
                source_agent_execution_id: Some(agent_exec_id.to_string()),
                source_stage_execution_id: Some(stage_execution_id.to_string()),
                source_session_generation_id: session_generation_id.map(str::to_string),
                source_work_item_id: Some(work_item_id.to_string()),
                supersedes_generation_id: None,
                output_settlement: runtime_facts.output_settlement.clone(),
                partial: runtime_facts.output_settlement
                    == AgentOutputSettlement::ValidOutputsFromFailedExecution,
                warnings,
            };
            let captured_bytes = captured_outputs
                .iter()
                .find(|o| {
                    o.declared.output_name == generation_input.canonical_path
                        || o.declared.target_path == generation_input.raw_path
                })
                .and_then(|o| o.machine_bytes.as_ref().map(|b| b.len() as i64))
                .unwrap_or(0);
            prepared_imports.push(PreparedDeclaredContractImport::ContractGeneration(
                generation_input,
                captured_bytes,
            ));
        }

        let original_declared_artifact_count = declared_artifacts_to_insert.len();
        let declared_artifacts_to_insert = filter_duplicate_approved_proposal_declared_artifacts(
            persisted_artifacts,
            declared_artifacts_to_insert,
        );
        if declared_artifacts_to_insert.len() != original_declared_artifact_count {
            warn!(
                agent_execution_id = %agent_exec_id,
                stage_execution_id = %stage_execution_id,
                "Ignoring duplicate declared approved_proposal artifact because a frozen version already exists"
            );
        }
        let tx_started = Instant::now();
        let mut tx = self
            .begin_executor_transaction(
                "executor.import_declared_outputs",
                format!("executor.import_declared_outputs:{agent_exec_id}"),
            )
            .await?;
        if work_items::host_interruption_owns_attempt_tx(&mut tx, agent_exec_id).await? {
            tx.commit().await?;
            return Err(WorkItemRequeued {
                work_item_id: work_item_id.to_string(),
                reason: "host_interruption_owns_provider_result",
            }
            .into());
        }
        for artifact in &declared_artifacts_to_insert {
            artifacts::insert_tx(&mut tx, artifact).await?;
        }
        let mut projection_dirty = false;
        // P083: track late-output overflow for cancel_late_output_overflow latch.
        let mut late_outputs_ignored: i64 = 0;
        let mut _late_output_bytes: i64 = 0;
        for prepared_import in prepared_imports {
            let (decision, output_bytes_if_late) = match prepared_import {
                PreparedDeclaredContractImport::RunStateAdvisory(generation_input) => {
                    artifact_contracts::record_run_state_advisory_tx(&mut tx, generation_input)
                        .await?;
                    (SourceGenerationImportDecision::Activated, 0i64)
                }
                PreparedDeclaredContractImport::ContractGeneration(
                    generation_input,
                    output_bytes,
                ) => {
                    let d = if session_generation_id.is_some() {
                        artifact_contracts::import_generation_with_claim_cas_tx(
                            &mut tx,
                            artifact_claim_key,
                            source_session_generation_id,
                            generation_input,
                        )
                        .await?
                    } else {
                        artifact_contracts::upsert_generation_and_rebuild_tx(
                            &mut tx,
                            generation_input,
                        )
                        .await?;
                        SourceGenerationImportDecision::Activated
                    };
                    (d, output_bytes)
                }
            };
            if decision == SourceGenerationImportDecision::IgnoredLateOutputs {
                runtime_facts.output_settlement = AgentOutputSettlement::IgnoredLateOutputs;
                runtime_facts.late_output_count += 1;
                runtime_facts.ignored_late_output_count += 1;
                runtime_facts.valid_required_outputs = false;
                // P083 post_cancel_late_output_contract_v1: ignored late outputs MUST NOT
                // dirty the active projection. The latch is written inside this tx below
                // so active-projection mutations are strictly rejected as an invariant.
                late_outputs_ignored += 1;
                _late_output_bytes += output_bytes_if_late;
            } else {
                projection_dirty = true;
            }
        }
        if let Some(discovery_diagnostics) = discovery_diagnostics {
            agent_execution_discovery_diagnostics::upsert_tx(&mut tx, discovery_diagnostics)
                .await?;
        }
        if runtime_facts.failure_kind == Some(AgentFailureKind::ProviderQuota) {
            let ledger = agent_retry_budget_ledger::upsert_quota_failure_for_owner_tx(
                &mut tx,
                artifact_claim_key.run_id,
                artifact_claim_key.owner_kind.clone(),
                artifact_claim_key.owner_id.clone(),
                artifact_claim_key.stage_execution_id,
                agent_exec_id,
                runtime_facts.retry_after,
            )
            .await?;
            if artifact_claim_key.owner_kind == domain::mediation::OwnerKind::LeadConflictMediation
                && ledger.normal_budget_consumed
            {
                workflow_conflicts::record_mediation_retry_budget_exhausted_tx(
                    &mut tx,
                    &artifact_claim_key.run_id.to_string(),
                    &artifact_claim_key.owner_id,
                    None,
                    "provider_quota",
                    chrono::Utc::now(),
                )
                .await?;
            }
            runtime_facts.quota_ledger_id = Some(ledger.id);
        }
        if let Some(runtime_receipt) = runtime_receipt {
            let receipt_record =
                runtime_receipt_record_from_receipt(agent_exec_id, runtime_receipt, completed_at)?;
            agent_execution_runtime_receipts::upsert_tx(&mut tx, &receipt_record).await?;
        }
        let ignored_late_outputs = late_outputs_ignored > 0;
        if ignored_late_outputs {
            runtime_facts.output_settlement = AgentOutputSettlement::IgnoredLateOutputs;
            runtime_facts.valid_required_outputs = false;
            runtime_facts.failure_kind = None;
            runtime_facts.operator_action_hint = None;
            runtime_facts.supervision_classification =
                Some("cancelled_provider_late_output_ignored".to_string());
            work_items::fail_tx(
                &mut tx,
                work_item_id,
                "ignored_late_outputs: source output arrived after claim supersession/cancellation",
                completed_at,
            )
            .await?;
            if let Some(session_generation_id) = session_generation_id {
                if let Some(generation) =
                    sessions::find_generation_by_id_tx(&mut tx, session_generation_id).await?
                {
                    let active_session_generation_id = sqlx::query_scalar::<_, Option<String>>(
                        r#"SELECT active_generation_id
                           FROM session_lineages
                           WHERE id = ?1"#,
                    )
                    .bind(&generation.lineage_id)
                    .fetch_one(&mut **tx)
                    .await
                    .context("load active session generation for R17 readback")?
                    .unwrap_or_default();
                    sessions::end_generation_tx(
                        &mut tx,
                        session_generation_id,
                        domain::session::SessionGenerationStatus::Closed,
                        "ignored_late_outputs",
                        completed_at,
                    )
                    .await?;
                    let settlement = domain::recovery_matrix::build_late_output_settlement(
                        &agent_exec_id.to_string(),
                        work_item_id,
                        session_generation_id,
                        &active_session_generation_id,
                        "closed",
                        "ignored",
                        late_outputs_ignored,
                        "failed",
                        result_status == AgentStatus::Cancelled,
                    );
                    let readback = domain::recovery_matrix::set_readback_late_output_settlement(
                        domain::recovery_matrix::build_readback_v1(
                            "P082-R17",
                            "repaired",
                            "cancel",
                            domain::recovery_matrix::REASON_CANCELLED_PROVIDER_LATE_OUTPUT_IGNORED,
                            "Cancelled provider output ignored; source work item terminalized and active projection left unchanged.",
                            "artifact_contract_generations, agent_execution_runtime_facts, work_items, session_generations, session_events",
                            "artifact_contracts, agent_execution_runtime_facts, work_items, sessions",
                            work_item_id,
                            Some("session_events.details_json.p082_recovery_matrix_readback"),
                            "valid",
                            &completed_at.to_rfc3339(),
                        ),
                        settlement,
                    );
                    sessions::insert_event_tx(
                        &mut tx,
                        &domain::session::SessionEvent {
                            id: uuid::Uuid::new_v4().to_string(),
                            lineage_id: generation.lineage_id,
                            generation_id: session_generation_id.to_string(),
                            event_type: domain::session::SessionEventType::Closed,
                            recorded_at: completed_at,
                            details_json: Some(
                                serde_json::json!({
                                    "reason": "ignored_late_outputs",
                                    "agent_execution_id": agent_exec_id.to_string(),
                                    "source_work_item_id": work_item_id,
                                    "p082_recovery_matrix_readback": readback,
                                })
                                .to_string(),
                            ),
                        },
                    )
                    .await?;
                }
            }
        }
        agent_execution_runtime_facts::upsert_tx(&mut tx, &runtime_facts).await?;
        let invalidated_session_after_missing_outputs = if ignored_late_outputs {
            false
        } else {
            invalidate_generation_after_missing_required_outputs_tx(
                &mut tx,
                session_generation_id,
                &runtime_facts,
            )
            .await?
        };
        // Accepted output and terminal execution share the host-recovery lock.
        // Host phase one cannot select this attempt after its artifact commit.
        // P082 cancelled-late-output handling above retains its own terminal truth.
        if !ignored_late_outputs {
            agent_executions::update_completed_tx(
                &mut tx,
                agent_exec_id,
                final_agent_status.clone(),
                completed_at,
            )
            .await?;
        }
        artifact_contracts::close_source_generation_claim_tx(&mut tx, artifact_claim_key).await?;
        tx.commit().await?;
        db::pool::log_write_transaction("executor.import_declared_outputs", tx_started);

        if final_agent_status == AgentStatus::Failed {
            crate::shadow_escalation::try_write_shadow_escalation_from_runtime_facts(
                &self.pool,
                agent_exec_id,
                &runtime_facts,
                completed_at,
            )
            .await;
        }

        if invalidated_session_after_missing_outputs {
            if let Some(session_generation_id) = session_generation_id {
                let _ = self.acp.close_session(session_generation_id).await;
            }
        }
        for artifact in &declared_artifacts_to_insert {
            self.persist_implementation_self_assessment_summary_if_applicable(artifact)
                .await?;
            let _ = self
                .events
                .send(domain::events::DomainEvent::ArtifactCreated {
                    run_id: artifact.run_id,
                    artifact_id: artifact.id,
                });
        }
        if projection_dirty {
            artifact_contracts::export_projection_files(&self.pool, artifact_claim_key.run_id)
                .await?;
        }
        Ok(DeclaredContractImportResult {
            validation_summary,
            final_agent_status,
            degraded_outputs_satisfy_stage,
            output_settlement: runtime_facts.output_settlement.clone(),
        })
    }

    async fn validate_task_outputs_with_conflict_resolution_context(
        &self,
        run_id: RunId,
        stage_id: &str,
        agent_id: &str,
        captured_outputs: &[CapturedOutput],
    ) -> Result<TaskValidationSummary> {
        let mut summary = validate_task_outputs(captured_outputs);
        if let Some(required) = self
            .required_workflow_conflict_resolution_for_proposal_writer(run_id, stage_id, agent_id)
            .await?
        {
            if !proposal_writer_conflict_resolution_is_acknowledged(captured_outputs, &required) {
                let output_name = "proposal_revision_summary".to_string();
                summary.raw_output_exists = captured_outputs.iter().any(|output| {
                    output.declared.output_name == output_name && output.machine_bytes.is_some()
                });
                summary.failure_class =
                    Some(domain::validation::ValidationFailureClass::OutputContractMismatch);
                summary.failure_summary = Some(format!(
                    "proposal_writer output did not acknowledge resolved workflow conflict {}",
                    required.conflict_id
                ));
                if let Some(result) = summary
                    .output_results
                    .iter_mut()
                    .find(|result| result.output_name == output_name)
                {
                    result.status = domain::validation::ValidationStatus::Failed;
                    result.validation_error =
                        Some(workflow_conflict_resolution_validation_message(&required));
                } else {
                    summary
                        .output_results
                        .push(domain::validation::OutputValidationResult {
                            output_name,
                            contract_id: Some(
                                "proposal_revision_summary_conflict_resolution_v1".to_string(),
                            ),
                            status: domain::validation::ValidationStatus::Failed,
                            missing_fields: vec!["workflow_conflict_resolution".to_string()],
                            validation_error: Some(
                                workflow_conflict_resolution_validation_message(&required),
                            ),
                            raw_payload_size: 0,
                        });
                }
                return Ok(summary);
            }
        }

        let backlog_issues = self
            .proposal_writer_backlog_alignment_issues(run_id, agent_id, captured_outputs)
            .await?;
        if backlog_issues.is_empty() {
            return Ok(summary);
        }

        summary.failure_class =
            Some(domain::validation::ValidationFailureClass::OutputContractMismatch);
        summary.failure_summary = Some(
            backlog_issues
                .iter()
                .map(|issue| issue.validation_error.as_str())
                .collect::<Vec<_>>()
                .join("; "),
        );
        summary.raw_output_exists = backlog_issues.iter().any(|issue| {
            captured_outputs.iter().any(|output| {
                output.declared.output_name == issue.output_name && output.machine_bytes.is_some()
            })
        });
        for issue in backlog_issues {
            if let Some(result) = summary
                .output_results
                .iter_mut()
                .find(|result| result.output_name == issue.output_name)
            {
                result.status = domain::validation::ValidationStatus::Failed;
                if result.contract_id.is_none() {
                    result.contract_id = Some("proposal_writer_backlog_alignment_v1".to_string());
                }
                result.validation_error = Some(issue.validation_error);
            } else {
                summary
                    .output_results
                    .push(domain::validation::OutputValidationResult {
                        output_name: issue.output_name,
                        contract_id: Some("proposal_writer_backlog_alignment_v1".to_string()),
                        status: domain::validation::ValidationStatus::Failed,
                        missing_fields: Vec::new(),
                        validation_error: Some(issue.validation_error),
                        raw_payload_size: 0,
                    });
            }
        }
        Ok(summary)
    }

    async fn required_workflow_conflict_resolution_for_proposal_writer(
        &self,
        run_id: RunId,
        stage_id: &str,
        agent_id: &str,
    ) -> Result<Option<RequiredWorkflowConflictResolution>> {
        if agent_id != "proposal_writer" {
            return Ok(None);
        }
        let Some(cursor) = workflow_conflicts::get_transition_cursor(&self.pool, run_id).await?
        else {
            return Ok(None);
        };
        if cursor.cursor_status != "operator_transition_selected"
            || cursor.resume_policy != "continue_from_selected_transition"
            || cursor.current_state_id != stage_id
            || cursor.selected_next_state_id.as_deref() != Some(stage_id)
        {
            return Ok(None);
        }
        let Some(conflict_id) = cursor.conflict_id.as_deref() else {
            return Ok(None);
        };
        let history = workflow_conflicts::list_conflict_history_for_run(&self.pool, run_id).await?;
        let Some(conflict) = history
            .iter()
            .rev()
            .find(|conflict| conflict.conflict_id == conflict_id)
        else {
            return Ok(None);
        };
        let resolution_reason = conflict
            .resolution_record_json
            .as_ref()
            .and_then(|record| record.get("resolution_reason"))
            .and_then(serde_json::Value::as_str)
            .map(ToOwned::to_owned);
        let Some(resolution_reason) = resolution_reason else {
            return Ok(None);
        };

        Ok(Some(RequiredWorkflowConflictResolution {
            conflict_id: conflict.conflict_id.clone(),
            candidate_transition_hash: cursor
                .candidate_transition_hash
                .clone()
                .unwrap_or_else(|| conflict.candidate_transition_hash.clone()),
            selected_transition_id: cursor.selected_transition_id.clone(),
            selected_next_state_id: cursor.selected_next_state_id.clone(),
            resolution_reason,
        }))
    }

    async fn proposal_writer_backlog_alignment_issues(
        &self,
        run_id: RunId,
        agent_id: &str,
        captured_outputs: &[CapturedOutput],
    ) -> Result<Vec<ProposalWriterBacklogValidationIssue>> {
        if agent_id != "proposal_writer" {
            return Ok(Vec::new());
        }
        let Some(backlog_artifact) = artifacts::list_by_run(&self.pool, run_id)
            .await?
            .into_iter()
            .filter(|artifact| artifact.name == "score_lift_backlog")
            .max_by_key(|artifact| artifact.created_at)
        else {
            return Ok(Vec::new());
        };
        let backlog_bytes = match std::fs::read(&backlog_artifact.file_path) {
            Ok(bytes) => bytes,
            Err(error) => {
                warn!(
                    run_id = %run_id,
                    path = %backlog_artifact.file_path,
                    error = %error,
                    "proposal_writer backlog alignment validation skipped: unable to read score_lift_backlog"
                );
                return Ok(Vec::new());
            }
        };
        let Some(backlog) = parse_proposal_writer_backlog_context(&backlog_bytes) else {
            return Ok(Vec::new());
        };
        let mut issues =
            proposal_writer_backlog_alignment_issues_from_outputs(captured_outputs, &backlog);
        if let Some(run) = db::repos::runs::find_by_id(&self.pool, run_id).await? {
            if let Some(issue) =
                proposal_current_freeze_readiness_issue(captured_outputs, &run.workspace_root)?
            {
                issues.push(issue);
            }
        }
        Ok(issues)
    }

    async fn persist_undeclared_envelope_artifacts(
        &self,
        run: &domain::run::Run,
        declared_outputs: &[DeclaredOutput],
        discovered_artifacts: &[acp::DiscoveredArtifact],
        stage_id: &str,
        agent_id: &str,
        provider: &str,
        model: Option<String>,
        created_at: chrono::DateTime<chrono::Utc>,
    ) -> Result<Vec<domain::artifact::Artifact>> {
        let declared_names: std::collections::HashSet<&str> = declared_outputs
            .iter()
            .flat_map(|declared| {
                std::iter::once(declared.output_name.as_str())
                    .chain(declared.companion_output_name.as_deref().into_iter())
            })
            .collect();
        let mut artifacts_out = Vec::new();

        for discovered in discovered_artifacts {
            if discovered.source_path.is_some() || declared_names.contains(discovered.name.as_str())
            {
                continue;
            }
            if should_ignore_undeclared_envelope_artifact(&discovered.name) {
                warn!(
                    stage_id = %stage_id,
                    agent_id = %agent_id,
                    provider = %provider,
                    "Ignoring undeclared approved_proposal envelope artifact to preserve frozen proposal immutability"
                );
                continue;
            }

            let (format, extension) = infer_artifact_format_from_content(&discovered.content);
            let file_stem = sanitize_artifact_name_for_path(&discovered.name);
            let artifact_id = domain::ids::ArtifactId::new();
            let path = std::path::Path::new(&run.artifact_root)
                .join("undeclared_envelope_outputs")
                .join(stage_id)
                .join(format!("{}-{}.{}", file_stem, artifact_id, extension));
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent).map_err(|e| {
                    anyhow::anyhow!(
                        "create undeclared envelope artifact dir {}: {}",
                        parent.display(),
                        e
                    )
                })?;
            }
            std::fs::write(&path, &discovered.content).map_err(|e| {
                anyhow::anyhow!(
                    "write undeclared envelope artifact {}: {}",
                    path.display(),
                    e
                )
            })?;

            let artifact = domain::artifact::Artifact {
                id: artifact_id,
                run_id: run.id,
                stage_id: stage_id.to_string(),
                agent_id: agent_id.to_string(),
                name: discovered.name.clone(),
                contract_id: format!("{}.output", provider),
                format,
                file_path: path.to_string_lossy().into_owned(),
                checksum_sha256: None,
                size_bytes: Some(path.metadata().map(|meta| meta.len() as i64).unwrap_or(0)),
                provider: provider.to_string(),
                model: model.clone(),
                created_at,
                is_pinned: false,
                report_kind: None,
                report_version: None,
                agent_execution_id: None,
            };
            artifacts::insert(&self.pool, &artifact).await?;
            let _ = self
                .events
                .send(domain::events::DomainEvent::ArtifactCreated {
                    run_id: run.id,
                    artifact_id: artifact.id,
                });
            artifacts_out.push(artifact);
        }

        Ok(artifacts_out)
    }

    async fn persist_transcript_artifact_if_present(
        &self,
        run: &domain::run::Run,
        stage_id: &str,
        agent_id: &str,
        provider: &str,
        model: Option<String>,
        agent_execution_id: domain::ids::AgentExecutionId,
        created_at: chrono::DateTime<chrono::Utc>,
        transcript_text: Option<&str>,
    ) -> Result<Option<domain::artifact::Artifact>> {
        let artifact = self
            .build_transcript_artifact_if_present(
                run,
                stage_id,
                agent_id,
                provider,
                model,
                agent_execution_id,
                created_at,
                transcript_text,
            )
            .await?;
        if let Some(artifact) = artifact.as_ref() {
            artifacts::insert(&self.pool, artifact).await?;
            let _ = self
                .events
                .send(domain::events::DomainEvent::ArtifactCreated {
                    run_id: run.id,
                    artifact_id: artifact.id,
                });
        }
        Ok(artifact)
    }

    async fn build_transcript_artifact_if_present(
        &self,
        run: &domain::run::Run,
        stage_id: &str,
        agent_id: &str,
        provider: &str,
        model: Option<String>,
        agent_execution_id: domain::ids::AgentExecutionId,
        created_at: chrono::DateTime<chrono::Utc>,
        transcript_text: Option<&str>,
    ) -> Result<Option<domain::artifact::Artifact>> {
        if std::env::var("CHAINWORKS_PERSIST_ACP_TRANSCRIPTS")
            .ok()
            .as_deref()
            != Some("1")
        {
            return Ok(None);
        }
        let Some(transcript_text) = transcript_text.filter(|text| !text.trim().is_empty()) else {
            return Ok(None);
        };
        if transcript_text.contains("\"CHAINWORKS_OUTPUT\"")
            || transcript_text.contains("<<<CHAINWORKS_OUTPUT")
        {
            return Ok(None);
        }

        let artifact_id = domain::ids::ArtifactId::new();
        let relative_path = format!(
            "evidence/runs/{}/stages/{}/agents/{}/transcripts/{}-{}.md",
            run.id, stage_id, agent_id, agent_id, agent_execution_id
        );
        let spool = db::evidence_spool::write_spool_file(
            std::path::Path::new(&run.artifact_root),
            &run.id.to_string(),
            &relative_path,
            transcript_text.as_bytes(),
        )
        .await
        .map_err(|e| anyhow::anyhow!("write transcript evidence spool: {e}"))?;
        let summary_json = serde_json::json!({
            "line_count": transcript_text.lines().count(),
            "byte_count": spool.size_bytes,
            "producer_label": agent_id
        })
        .to_string();
        let spool_ref = evidence_spool_refs::EvidenceSpoolRef {
            id: format!("evsp_transcript_{agent_execution_id}"),
            metadata_version: 1,
            run_id: run.id.to_string(),
            stage_execution_id: None,
            stage_id: Some(stage_id.to_string()),
            agent_execution_id: Some(agent_execution_id.to_string()),
            agent_id: Some(agent_id.to_string()),
            kind: evidence_spool_refs::EvidenceKind::Transcript,
            relative_path: spool.relative_path.clone(),
            size_bytes: spool.size_bytes as i64,
            checksum_algorithm: "sha256".to_string(),
            checksum: spool.checksum.clone(),
            producer_operation: "p075_acp_transcript_spool_ref_insert".to_string(),
            content_type: Some("text/markdown; charset=utf-8".to_string()),
            summary_json: Some(summary_json),
            created_at,
            status: evidence_spool_refs::EvidenceSpoolRefStatus::Available,
        };
        match evidence_spool_refs::insert_idempotent_via_dbwriter(&self.db_writer, spool_ref).await
        {
            WriteResult::Committed | WriteResult::Coalesced => {}
            other => {
                return Err(anyhow::anyhow!(
                    "transcript evidence spool metadata was not committed: {other:?}"
                ));
            }
        }
        let path = std::path::Path::new(&run.artifact_root).join(&spool.relative_path);

        let artifact = domain::artifact::Artifact {
            id: artifact_id,
            run_id: run.id,
            stage_id: stage_id.to_string(),
            agent_id: agent_id.to_string(),
            name: format!("{agent_id}_transcript"),
            contract_id: "acp_transcript_v1".to_string(),
            format: ArtifactFormat::Markdown,
            file_path: path.to_string_lossy().into_owned(),
            checksum_sha256: Some(spool.checksum),
            size_bytes: Some(spool.size_bytes as i64),
            provider: provider.to_string(),
            model,
            created_at,
            is_pinned: false,
            report_kind: Some("agent_transcript".to_string()),
            report_version: Some(1),
            // P017 R5 / API-003: stamp the direct execution-attempt FK
            // so MCP/GraphQL `execution_attempts.artifacts` can attribute
            // this transcript to the exact attempt that produced it
            // (cross-retry isolation).
            agent_execution_id: Some(agent_execution_id.to_string()),
        };
        Ok(Some(artifact))
    }

    async fn persist_generic_artifact(
        &self,
        path: &str,
        run_id: RunId,
        stage_id: &str,
        agent_id: &str,
        provider: &str,
        model: Option<String>,
        created_at: chrono::DateTime<chrono::Utc>,
    ) -> Result<Option<domain::artifact::Artifact>> {
        let name = std::path::Path::new(path)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("artifact");
        let format = std::path::Path::new(path)
            .extension()
            .and_then(|e| e.to_str())
            .and_then(|ext| match ext {
                "md" | "markdown" => Some(ArtifactFormat::Markdown),
                "diff" | "patch" => Some(ArtifactFormat::Diff),
                "json" => Some(ArtifactFormat::Json),
                "txt" => Some(ArtifactFormat::Report),
                _ => None,
            })
            .unwrap_or(ArtifactFormat::Json);
        self.persist_artifact_if_present(
            path,
            run_id,
            stage_id,
            agent_id,
            name,
            &format!("{}.output", provider),
            format,
            provider,
            model,
            None,
            None,
            None,
            created_at,
        )
        .await
    }

    async fn persist_artifact_if_present(
        &self,
        path: &str,
        run_id: RunId,
        stage_id: &str,
        agent_id: &str,
        name: &str,
        contract_id: &str,
        format: ArtifactFormat,
        provider: &str,
        model: Option<String>,
        report_kind: Option<&str>,
        source_stage_execution_id: Option<domain::ids::StageExecutionId>,
        source_agent_execution_id: Option<domain::ids::AgentExecutionId>,
        created_at: chrono::DateTime<chrono::Utc>,
    ) -> Result<Option<domain::artifact::Artifact>> {
        let artifact_path = std::path::Path::new(path);
        if !artifact_path.is_file() {
            return Ok(None);
        }
        let size_bytes = artifact_path.metadata().ok().map(|meta| meta.len() as i64);
        let artifact = domain::artifact::Artifact {
            id: domain::ids::ArtifactId::new(),
            run_id,
            stage_id: stage_id.to_string(),
            agent_id: agent_id.to_string(),
            name: name.to_string(),
            contract_id: contract_id.to_string(),
            format,
            file_path: path.to_string(),
            checksum_sha256: None,
            size_bytes,
            provider: provider.to_string(),
            model,
            created_at,
            is_pinned: false,
            report_kind: report_kind.map(str::to_string),
            report_version: None,
            agent_execution_id: None,
        };
        artifacts::insert(&self.pool, &artifact).await?;
        if domain::artifact_contracts::known_contract_id(contract_id) {
            artifact_contracts::upsert_generation_and_rebuild(
                &self.pool,
                domain::artifact_contracts::ActiveArtifactGenerationInput {
                    run_id,
                    artifact_id: artifact.id,
                    contract_id: contract_id.to_string(),
                    canonical_path: path.to_string(),
                    raw_path: path.to_string(),
                    raw_status: raw_status_from_artifact_path(path),
                    generation_id: artifact.id.to_string(),
                    source_agent_execution_id: source_agent_execution_id.map(|id| id.to_string()),
                    source_stage_execution_id: source_stage_execution_id.map(|id| id.to_string()),
                    source_session_generation_id: None,
                    source_work_item_id: None,
                    supersedes_generation_id: None,
                    output_settlement: domain::agent::AgentOutputSettlement::None,
                    partial: false,
                    warnings: Vec::new(),
                },
            )
            .await?;
        }
        let _ = self
            .events
            .send(domain::events::DomainEvent::ArtifactCreated {
                run_id,
                artifact_id: artifact.id,
            });
        Ok(Some(artifact))
    }

    fn prepare_artifact_if_present(
        &self,
        path: &str,
        run_id: RunId,
        stage_id: &str,
        agent_id: &str,
        name: &str,
        contract_id: &str,
        format: ArtifactFormat,
        provider: &str,
        model: Option<String>,
        report_kind: Option<&str>,
        workspace_root: &str,
        created_at: chrono::DateTime<chrono::Utc>,
    ) -> Result<Option<domain::artifact::Artifact>> {
        let artifact_path = std::path::Path::new(path);
        if !artifact_path.is_file() {
            return Ok(None);
        }
        let (checksum_sha256, size_bytes) = declared_artifact_digest(artifact_path)?;
        let artifact = domain::artifact::Artifact {
            id: domain::ids::ArtifactId::new(),
            run_id,
            stage_id: stage_id.to_string(),
            agent_id: agent_id.to_string(),
            name: name.to_string(),
            contract_id: contract_id.to_string(),
            format,
            file_path: stored_artifact_file_path(name, path, workspace_root),
            checksum_sha256: Some(checksum_sha256),
            size_bytes: Some(size_bytes),
            provider: provider.to_string(),
            model,
            created_at,
            is_pinned: false,
            report_kind: report_kind.map(str::to_string),
            report_version: None,
            agent_execution_id: None,
        };
        Ok(Some(artifact))
    }

    async fn persist_session_checkpoint_artifact_if_needed(
        &self,
        run: &domain::run::Run,
        stage_id: &str,
        agent_id: &str,
        provider: &str,
        model: Option<String>,
        prompt: &str,
        created_at: chrono::DateTime<chrono::Utc>,
        decision: &SessionPolicyDecision,
    ) -> Result<()> {
        let Some(checkpoint_id_raw) = decision
            .generation
            .rehydrated_from_checkpoint_artifact_id
            .as_deref()
        else {
            return Ok(());
        };
        let checkpoint_id: domain::ids::ArtifactId = checkpoint_id_raw
            .parse()
            .map_err(|e| anyhow::anyhow!("parse checkpoint artifact id: {}", e))?;
        if artifacts::find_by_id(&self.pool, checkpoint_id)
            .await?
            .is_some()
        {
            return Ok(());
        }

        let path = std::path::Path::new(&run.artifact_root)
            .join("session_checkpoints")
            .join(stage_id)
            .join(format!("{checkpoint_id}.json"));
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| {
                anyhow::anyhow!("create session checkpoint dir {}: {}", parent.display(), e)
            })?;
        }

        let disposition = serde_json::to_value(&decision.disposition)
            .ok()
            .and_then(|value| value.as_str().map(str::to_string));
        let payload = serde_json::json!({
            "kind": "session_checkpoint",
            "session_lineage_id": decision.lineage.id,
            "session_generation_id": decision.generation.id,
            "session_reuse_disposition": disposition,
            "prompt": prompt,
            "runtime_provider": provider,
            "runtime_model": model,
            "created_at": created_at.to_rfc3339(),
        });
        let bytes = serde_json::to_vec_pretty(&payload)?;
        std::fs::write(&path, &bytes).map_err(|e| {
            anyhow::anyhow!(
                "write session checkpoint artifact {}: {}",
                path.display(),
                e
            )
        })?;

        let artifact = domain::artifact::Artifact {
            id: checkpoint_id,
            run_id: run.id,
            stage_id: stage_id.to_string(),
            agent_id: agent_id.to_string(),
            name: "session_checkpoint".into(),
            contract_id: "session_checkpoint_v1".into(),
            format: domain::artifact::ArtifactFormat::Json,
            file_path: path.to_string_lossy().into_owned(),
            checksum_sha256: None,
            size_bytes: Some(bytes.len() as i64),
            provider: provider.to_string(),
            model,
            created_at,
            is_pinned: false,
            report_kind: Some("session_checkpoint".into()),
            report_version: Some(1),
            agent_execution_id: None,
        };
        artifacts::insert(&self.pool, &artifact).await?;
        let _ = self
            .events
            .send(domain::events::DomainEvent::ArtifactCreated {
                run_id: run.id,
                artifact_id: artifact.id,
            });
        Ok(())
    }

    async fn persist_validation_failure_artifact(
        &self,
        run: &domain::run::Run,
        stage_id: &str,
        agent_id: &str,
        provider: &str,
        model: Option<String>,
        _agent_execution_id: domain::ids::AgentExecutionId,
        _stage_execution_id: domain::ids::StageExecutionId,
        record: domain::validation::ValidationFailureRecord,
    ) -> Result<domain::artifact::Artifact> {
        let artifact_name = format!("validation_failure_{}_{}", agent_id, record.id);
        let path = std::path::Path::new(&run.artifact_root).join(format!("{artifact_name}.json"));
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| {
                anyhow::anyhow!("create validation artifact dir {}: {}", parent.display(), e)
            })?;
        }
        let encoded = serde_json::to_string_pretty(&record)?;
        std::fs::write(&path, encoded).map_err(|e| {
            anyhow::anyhow!(
                "write validation failure artifact {}: {}",
                path.display(),
                e
            )
        })?;

        let artifact = domain::artifact::Artifact {
            id: record.artifact_id,
            run_id: run.id,
            stage_id: stage_id.to_string(),
            agent_id: agent_id.to_string(),
            name: artifact_name,
            contract_id: "validation_failure_record".to_string(),
            format: ArtifactFormat::Json,
            file_path: path.to_string_lossy().into_owned(),
            checksum_sha256: None,
            size_bytes: Some(path.metadata().map(|meta| meta.len() as i64).unwrap_or(0)),
            provider: provider.to_string(),
            model,
            created_at: chrono::Utc::now(),
            is_pinned: false,
            report_kind: Some("validation_failure".to_string()),
            report_version: Some(1),
            agent_execution_id: None,
        };
        artifacts::insert(&self.pool, &artifact).await?;
        validation::insert(&self.pool, &record).await?;
        let _ = self
            .events
            .send(domain::events::DomainEvent::ArtifactCreated {
                run_id: run.id,
                artifact_id: artifact.id,
            });
        Ok(artifact)
    }

    async fn load_release_artifact<T: DeserializeOwned>(
        &self,
        run_id: RunId,
        name: &str,
    ) -> Result<T> {
        let rows = artifacts::list_by_run(&self.pool, run_id).await?;
        let artifact = rows
            .into_iter()
            .rev()
            .find(|artifact| artifact.name == name)
            .ok_or_else(|| {
                anyhow::anyhow!(
                    "ConnectPublishService requires git_push_receipt and release_manifest inputs."
                )
            })?;
        let json = std::fs::read_to_string(&artifact.file_path)
            .map_err(|e| anyhow::anyhow!("read artifact {}: {}", artifact.file_path, e))?;
        serde_json::from_str(&json)
            .map_err(|e| anyhow::anyhow!("decode artifact {}: {}", artifact.file_path, e))
    }

    fn prepare_release_json_artifact<T: Serialize>(
        &self,
        run: &domain::run::Run,
        stage_id: &str,
        agent_id: &str,
        provider: &str,
        model: Option<String>,
        name: &str,
        value: &T,
    ) -> Result<Artifact> {
        let path = self.resolve_release_artifact_path(run, name);
        if let Some(parent) = std::path::Path::new(&path).parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| anyhow::anyhow!("create artifact dir {}: {}", parent.display(), e))?;
        }
        let json = serde_json::to_string_pretty(value)?;
        std::fs::write(&path, &json)
            .map_err(|e| anyhow::anyhow!("write artifact {}: {}", path, e))?;

        Ok(Artifact {
            id: domain::ids::ArtifactId::new(),
            run_id: run.id,
            stage_id: stage_id.to_string(),
            agent_id: agent_id.to_string(),
            name: name.to_string(),
            contract_id: name.to_string(),
            format: ArtifactFormat::Json,
            file_path: path,
            checksum_sha256: None,
            size_bytes: Some(json.len() as i64),
            provider: provider.to_string(),
            model,
            created_at: chrono::Utc::now(),
            is_pinned: false,
            report_kind: None,
            report_version: None,
            agent_execution_id: None,
        })
    }

    fn p078_side_effect_evidence_root(
        &self,
        run: &domain::run::Run,
        stage_execution_id: domain::ids::StageExecutionId,
        agent_id: &str,
        effect_kind: &EffectKind,
        idempotency_key: &str,
    ) -> Result<String> {
        let root = Path::new(&run.artifact_root)
            .join("evidence")
            .join("runs")
            .join(run.id.to_string())
            .join("stages")
            .join(stage_execution_id.to_string())
            .join("agents")
            .join(agent_id)
            .join("receipt")
            .join("side-effects")
            .join(effect_kind.to_string())
            .join(idempotency_key.replace(['/', ':'], "_"));
        std::fs::create_dir_all(&root).map_err(|e| {
            anyhow::anyhow!("create side-effect evidence root {}: {}", root.display(), e)
        })?;
        Ok(root.to_string_lossy().into_owned())
    }

    fn p078_expected_evidence_json(
        &self,
        effect_kind: &EffectKind,
        target_key: &str,
        evidence_root: &str,
    ) -> Result<String> {
        serde_json::to_string(&serde_json::json!({
            "schema_version": "p078_expected_side_effect_evidence_v1",
            "effect_kind": effect_kind.to_string(),
            "target_key": target_key,
            "evidence_root": evidence_root,
            "manifest_path": Path::new(evidence_root)
                .join("evidence-manifest.json")
                .to_string_lossy()
                .to_string(),
            "manifest_write_order": "manifest_last",
            "durability_protocol": "p075_write_spool_file",
            "required_files": [
                { "kind": "release_receipt", "file_name": "release-receipt.json", "required": true, "checksum_required": true, "size_required": true },
                { "kind": "stdout", "file_name": "stdout.log", "required": true, "checksum_required": true, "size_required": true },
                { "kind": "stderr", "file_name": "stderr.log", "required": true, "checksum_required": true, "size_required": true },
                { "kind": "git_ls_remote", "file_name": "git-ls-remote.json", "required": true, "checksum_required": true, "size_required": true },
                { "kind": "upload_readback", "file_name": "upload-readback.json", "required": true, "checksum_required": true, "size_required": true },
                { "kind": "archive_summary", "file_name": "archive-summary.json", "required": true, "checksum_required": true, "size_required": true },
                { "kind": "reconciliation_report", "file_name": "reconciliation-report.json", "required": true, "checksum_required": true, "size_required": true },
                { "kind": "evidence_manifest", "file_name": "evidence-manifest.json", "required": true, "checksum_required": true, "size_required": true, "write_order": "last" }
            ]
        }))
        .map_err(Into::into)
    }

    async fn write_p078_side_effect_evidence_manifest(
        &self,
        run: &domain::run::Run,
        stage_execution_id: domain::ids::StageExecutionId,
        stage_id: &str,
        agent_id: &str,
        evidence_root: &str,
        effect_kind: &EffectKind,
        receipt_path: &str,
        status: &str,
    ) -> Result<String> {
        let receipt_bytes = std::fs::read(receipt_path)
            .map_err(|e| anyhow::anyhow!("read side-effect receipt {}: {}", receipt_path, e))?;
        let receipt_sha = sha256_hex(&receipt_bytes);
        let evidence_root_hash = sha256_hex(evidence_root.as_bytes());
        let evidence_root_slug = &evidence_root_hash[..16];
        let artifact_root = Path::new(&run.artifact_root);
        tokio::fs::create_dir_all(artifact_root).await?;
        let now = chrono::Utc::now();

        struct SpoolInput {
            kind: &'static str,
            file_name: &'static str,
            evidence_kind: evidence_spool_refs::EvidenceKind,
            content_type: &'static str,
            source_artifact_path: Option<String>,
            bytes: Vec<u8>,
        }

        let json_bytes = |value: serde_json::Value| -> Result<Vec<u8>> {
            serde_json::to_vec_pretty(&value).map_err(Into::into)
        };
        let mut spool_inputs = vec![
            SpoolInput {
                kind: "release_receipt",
                file_name: "release-receipt.json",
                evidence_kind: evidence_spool_refs::EvidenceKind::Receipt,
                content_type: "application/json",
                source_artifact_path: Some(receipt_path.to_string()),
                bytes: receipt_bytes,
            },
            SpoolInput {
                kind: "stdout",
                file_name: "stdout.log",
                evidence_kind: evidence_spool_refs::EvidenceKind::Stdout,
                content_type: "text/plain",
                source_artifact_path: None,
                bytes: format!(
                    "P078 side-effect {} completed local evidence capture with status {}.\n",
                    effect_kind, status
                )
                .into_bytes(),
            },
            SpoolInput {
                kind: "stderr",
                file_name: "stderr.log",
                evidence_kind: evidence_spool_refs::EvidenceKind::Stderr,
                content_type: "text/plain",
                source_artifact_path: None,
                bytes: Vec::new(),
            },
            SpoolInput {
                kind: "git_ls_remote",
                file_name: "git-ls-remote.json",
                evidence_kind: evidence_spool_refs::EvidenceKind::DeliveryReadback,
                content_type: "application/json",
                source_artifact_path: None,
                bytes: json_bytes(serde_json::json!({
                    "schema_version": "p078_git_ls_remote_evidence_v1",
                    "effect_kind": effect_kind.to_string(),
                    "applicable": effect_kind == &EffectKind::GitPush,
                    "readback_source": "local_fake_gate_or_release_receipt",
                    "status": status
                }))?,
            },
            SpoolInput {
                kind: "upload_readback",
                file_name: "upload-readback.json",
                evidence_kind: evidence_spool_refs::EvidenceKind::DeliveryReadback,
                content_type: "application/json",
                source_artifact_path: None,
                bytes: json_bytes(serde_json::json!({
                    "schema_version": "p078_upload_readback_evidence_v1",
                    "effect_kind": effect_kind.to_string(),
                    "applicable": effect_kind == &EffectKind::ConnectUpload,
                    "readback_source": "local_fake_gate_or_release_receipt",
                    "status": status
                }))?,
            },
            SpoolInput {
                kind: "archive_summary",
                file_name: "archive-summary.json",
                evidence_kind: evidence_spool_refs::EvidenceKind::DeliveryReadback,
                content_type: "application/json",
                source_artifact_path: None,
                bytes: json_bytes(serde_json::json!({
                    "schema_version": "p078_archive_summary_evidence_v1",
                    "effect_kind": effect_kind.to_string(),
                    "applicable": effect_kind == &EffectKind::BuildArchive,
                    "readback_source": "local_fake_gate_or_release_receipt",
                    "status": status
                }))?,
            },
            SpoolInput {
                kind: "reconciliation_report",
                file_name: "reconciliation-report.json",
                evidence_kind: evidence_spool_refs::EvidenceKind::DeliveryReadback,
                content_type: "application/json",
                source_artifact_path: None,
                bytes: json_bytes(serde_json::json!({
                    "schema_version": "p078_reconciliation_report_v1",
                    "effect_kind": effect_kind.to_string(),
                    "status": "not_required_for_normal_settlement",
                    "operator_next_action": null
                }))?,
            },
        ];

        #[derive(Clone)]
        struct SpoolManifestEntry {
            kind: String,
            file_name: String,
            path: String,
            relative_path: String,
            sha256: String,
            size_bytes: u64,
            source_artifact_path: Option<String>,
        }

        let mut manifest_entries = Vec::with_capacity(spool_inputs.len());
        let mut spooled_bytes = 0u64;
        for input in spool_inputs.drain(..) {
            let relative_path = format!(
                "evidence/runs/{}/stages/{}/agents/{}/receipt/side-effects/{}/{}/{}",
                run.id,
                stage_execution_id,
                agent_id,
                effect_kind,
                evidence_root_slug,
                input.file_name
            );
            let spool = db::evidence_spool::write_spool_file(
                artifact_root,
                &run.id.to_string(),
                &relative_path,
                &input.bytes,
            )
            .await
            .map_err(|e| anyhow::anyhow!("write P078 {} evidence spool: {e}", input.kind))?;
            spooled_bytes += spool.size_bytes;
            let spool_ref = evidence_spool_refs::EvidenceSpoolRef {
                id: format!(
                    "evsp_p078_{}_{}",
                    input.kind,
                    &sha256_hex(spool.relative_path.as_bytes())[..24]
                ),
                metadata_version: 1,
                run_id: run.id.to_string(),
                stage_execution_id: Some(stage_execution_id.to_string()),
                stage_id: Some(stage_id.to_string()),
                agent_execution_id: None,
                agent_id: Some(agent_id.to_string()),
                kind: input.evidence_kind,
                relative_path: spool.relative_path.clone(),
                size_bytes: spool.size_bytes as i64,
                checksum_algorithm: spool.checksum_algorithm.to_string(),
                checksum: spool.checksum.clone(),
                producer_operation: format!("p078_side_effect_{}_spool_ref_insert", input.kind),
                content_type: Some(input.content_type.to_string()),
                summary_json: Some(
                    serde_json::json!({
                        "byte_count": spool.size_bytes,
                        "producer_label": format!("p078_side_effect_{}", input.kind),
                        "started_at": now.to_rfc3339(),
                        "finished_at": now.to_rfc3339()
                    })
                    .to_string(),
                ),
                created_at: now,
                status: evidence_spool_refs::EvidenceSpoolRefStatus::Available,
            };
            match evidence_spool_refs::insert_idempotent_via_dbwriter(&self.db_writer, spool_ref)
                .await
            {
                WriteResult::Committed | WriteResult::Coalesced => {}
                other => {
                    return Err(anyhow::anyhow!(
                        "P078 {} evidence spool metadata was not committed: {other:?}",
                        input.kind
                    ));
                }
            }
            manifest_entries.push(SpoolManifestEntry {
                kind: input.kind.to_string(),
                file_name: input.file_name.to_string(),
                path: spool.absolute_path.to_string_lossy().to_string(),
                relative_path: spool.relative_path.clone(),
                sha256: spool.checksum.clone(),
                size_bytes: spool.size_bytes,
                source_artifact_path: input.source_artifact_path,
            });
        }
        info!(
            metric_name = "side_effect_evidence_spooled_bytes_total",
            effect_kind = %effect_kind,
            status,
            bytes = spooled_bytes,
            "p078_side_effect_metric"
        );
        info!(
            metric_name = "side_effect_evidence_disk_bytes",
            effect_kind = %effect_kind,
            status,
            bytes = spooled_bytes,
            "p078_side_effect_metric"
        );

        let manifest = serde_json::json!({
            "schema_version": "p078_side_effect_evidence_manifest_v1",
            "effect_kind": effect_kind.to_string(),
            "status": status,
            "generated_at": now.to_rfc3339(),
            "manifest_write_order": "manifest_last",
            "durability_protocol": "p075_write_spool_file",
            "files": manifest_entries.iter().map(|entry| serde_json::json!({
                "kind": &entry.kind,
                "path": &entry.path,
                "relative_path": &entry.relative_path,
                "source_artifact_path": &entry.source_artifact_path,
                "file_name": &entry.file_name,
                "sha256": &entry.sha256,
                "size_bytes": entry.size_bytes
            })).collect::<Vec<_>>()
        });
        let bytes = serde_json::to_vec_pretty(&manifest)?;
        let manifest_relative_path = format!(
            "evidence/runs/{}/stages/{}/agents/{}/receipt/side-effects/{}/{}/evidence-manifest.json",
            run.id,
            stage_execution_id,
            agent_id,
            effect_kind,
            evidence_root_slug
        );
        let manifest_spool = db::evidence_spool::write_spool_file(
            artifact_root,
            &run.id.to_string(),
            &manifest_relative_path,
            &bytes,
        )
        .await
        .map_err(|e| anyhow::anyhow!("write P078 evidence manifest spool: {e}"))?;
        let manifest_spool_ref = evidence_spool_refs::EvidenceSpoolRef {
            id: format!(
                "evsp_p078_manifest_{}",
                &sha256_hex(manifest_spool.relative_path.as_bytes())[..24]
            ),
            metadata_version: 1,
            run_id: run.id.to_string(),
            stage_execution_id: Some(stage_execution_id.to_string()),
            stage_id: Some(stage_id.to_string()),
            agent_execution_id: None,
            agent_id: Some(agent_id.to_string()),
            kind: evidence_spool_refs::EvidenceKind::Receipt,
            relative_path: manifest_spool.relative_path.clone(),
            size_bytes: manifest_spool.size_bytes as i64,
            checksum_algorithm: manifest_spool.checksum_algorithm.to_string(),
            checksum: manifest_spool.checksum.clone(),
            producer_operation: "p078_side_effect_manifest_spool_ref_insert".to_string(),
            content_type: Some("application/json".to_string()),
            summary_json: Some(
                serde_json::json!({
                    "byte_count": manifest_spool.size_bytes,
                    "producer_label": "p078_side_effect_manifest",
                    "started_at": now.to_rfc3339(),
                    "finished_at": now.to_rfc3339()
                })
                .to_string(),
            ),
            created_at: now,
            status: evidence_spool_refs::EvidenceSpoolRefStatus::Available,
        };
        match evidence_spool_refs::insert_idempotent_via_dbwriter(
            &self.db_writer,
            manifest_spool_ref,
        )
        .await
        {
            WriteResult::Committed | WriteResult::Coalesced => {}
            other => {
                return Err(anyhow::anyhow!(
                    "P078 manifest evidence spool metadata was not committed: {other:?}"
                ));
            }
        }
        let receipt_entry = manifest_entries
            .iter()
            .find(|entry| entry.kind == "release_receipt")
            .ok_or_else(|| {
                anyhow::anyhow!("P078 evidence manifest missing release_receipt entry")
            })?;
        Ok(serde_json::to_string(&serde_json::json!({
            "schema_version": "p078_observed_evidence_summary_v1",
            "manifest_path": manifest_spool.absolute_path.to_string_lossy().to_string(),
            "manifest_relative_path": manifest_spool.relative_path.clone(),
            "manifest_sha256": manifest_spool.checksum.clone(),
            "manifest_size_bytes": manifest_spool.size_bytes,
            "receipt_path": receipt_path,
            "receipt_spool_path": receipt_entry.path.clone(),
            "receipt_spool_relative_path": receipt_entry.relative_path.clone(),
            "receipt_sha256": receipt_sha,
            "status": status,
            "file_count": manifest_entries.len() + 1,
            "manifest_file_count": manifest_entries.len(),
            "spooled_bytes": spooled_bytes + manifest_spool.size_bytes,
            "durability_protocol": "p075_write_spool_file"
        }))?)
    }

    async fn prepare_delivery_receipt_artifact_if_absent(
        &self,
        run: &domain::run::Run,
        delivery_config: &DeliveryConfiguration,
        release_result: &ReleaseResult,
        idea_title: &str,
        review_status: Option<&str>,
        stage_id: &str,
        provider: &str,
        model: Option<String>,
    ) -> Result<Option<Artifact>> {
        // P080: build the release-receipt reconciliation section separately so it
        // appears as a top-level field in the receipt JSON, not nested inside
        // rollout_contract_readback (proposal §8.2 placement requirement).
        let p080_reconciliation_section =
            Some(p080::p080_release_receipt_section(&self.pool, &run.id.to_string()).await);

        let rollout_contract_readback = {
            let base = rollout_contract_checks::find_terminal_rollout_contract_check_for_run(
                &self.pool,
                run.id.inner(),
            )
            .await?
            .map(|check| check.operator_readback_json_for_lane("release_receipt"));
            // Merge live P087 fields into the release_receipt readback lane.
            // P080 is now a separate top-level field (not merged here).
            match base {
                Some(base_val) => {
                    let p087 = storage_health::p087_rollout_readback_fields(&self.pool).await;
                    if let Some(base_obj) = base_val.as_object() {
                        let mut merged = base_obj.clone();
                        if let Some(p087_obj) = p087.as_object() {
                            for (k, v) in p087_obj {
                                merged.insert(k.clone(), v.clone());
                            }
                        }
                        // P083 post_cancel_late_output_contract_v1: include overflow readback in
                        // release_receipt lane per rollout_readback_api_parity_v1.
                        let run_id_str = run.id.to_string();
                        let overflow_rows = db::repos::cancel_late_output_overflow::find_by_run_id(
                            &self.pool,
                            &run_id_str,
                        )
                        .await
                        .unwrap_or_default();
                        let overflow_json: Vec<serde_json::Value> = overflow_rows
                            .iter()
                            .map(|r| {
                                serde_json::json!({
                                    "scope": r.scope,
                                    "normalized_run_id": r.normalized_run_id,
                                    "normalized_provider_session_id": r.normalized_provider_session_id,
                                    "cancellation_epoch": r.cancellation_epoch,
                                    "overflow_kind": r.overflow_kind,
                                    "dropped_message_count": r.dropped_message_count,
                                    "dropped_byte_count": r.dropped_byte_count,
                                    "quarantine_uri": r.quarantine_uri,
                                    "reservation_release_state": r.reservation_release_state,
                                    "projection_mutation_blocked": r.projection_mutation_blocked,
                                })
                            })
                            .collect();
                        merged.insert(
                            "p083_cancel_late_output_overflow".to_string(),
                            serde_json::Value::Array(overflow_json),
                        );
                        Some(serde_json::Value::Object(merged))
                    } else {
                        Some(base_val)
                    }
                }
                None => None,
            }
        };
        let receipt = match DeliveryReceiptBuilder::build_receipt_with_carry_forward(
            run,
            delivery_config,
            Some(release_result),
            rollout_contract_readback,
            p080_reconciliation_section,
            idea_title,
            review_status,
            crate::run_carry_forward::readback::report_fields(
                &self.pool,
                run.id,
                self.continuation_readback,
            )
            .await?,
        ) {
            Some(receipt) => receipt,
            None => return Ok(None),
        };
        let path = self.resolve_release_artifact_path(run, "delivery_receipt");
        if std::path::Path::new(&path).exists() {
            return Ok(None);
        }
        let mut artifact = self.prepare_release_json_artifact(
            run,
            stage_id,
            "system_delivery",
            provider,
            model,
            "delivery_receipt",
            &receipt,
        )?;
        let (checksum, size_bytes) = declared_artifact_digest(std::path::Path::new(&path))?;
        artifact.checksum_sha256 = Some(checksum);
        artifact.size_bytes = Some(size_bytes);
        Ok(Some(artifact))
    }

    fn build_advance_run_work_item(&self, run_id: RunId) -> Result<WorkItem> {
        let now = chrono::Utc::now();
        Ok(WorkItem {
            id: uuid::Uuid::new_v4().to_string(),
            kind: WorkItemKind::AdvanceRun,
            payload_json: serde_json::to_string(&serde_json::json!({
                "run_id": run_id.to_string(),
            }))?,
            status: WorkItemStatus::Pending,
            run_id: Some(run_id),
            stage_id: None,
            created_at: now,
            scheduled_at: now,
            attempt_count: 0,
            last_error: None,
        })
    }

    async fn persist_delivery_receipt_if_absent(
        &self,
        run: &domain::run::Run,
        delivery_config: &DeliveryConfiguration,
        release_result: &ReleaseResult,
        idea_title: &str,
        review_status: Option<&str>,
        stage_id: &str,
        provider: &str,
        model: Option<String>,
    ) -> Result<Option<String>> {
        let Some(artifact) = self
            .prepare_delivery_receipt_artifact_if_absent(
                run,
                delivery_config,
                release_result,
                idea_title,
                review_status,
                stage_id,
                provider,
                model,
            )
            .await?
        else {
            return Ok(None);
        };
        let path = artifact.file_path.clone();
        artifacts::insert(&self.pool, &artifact).await?;
        let _ = self
            .events
            .send(domain::events::DomainEvent::ArtifactCreated {
                run_id: run.id,
                artifact_id: artifact.id,
            });
        Ok(Some(path))
    }

    fn resolve_release_artifact_path(&self, run: &domain::run::Run, name: &str) -> String {
        if let (Some(workflow_yaml_path), Some(agent_catalog_yaml_path)) =
            (&run.workflow_yaml_path, &run.agent_catalog_yaml_path)
        {
            if let Ok(plan) =
                workflow::compiler::compile(workflow_yaml_path, agent_catalog_yaml_path)
            {
                if let Some(template) = plan.artifact_paths.get(name) {
                    return crate::orchestrator::resolve_path_template(
                        template,
                        &run.workspace_root,
                        run.chainworks_meta_root.as_deref(),
                    );
                }
            }
        }
        release_artifact_path(&run.artifact_root, name)
    }

    async fn backfill_delivery_receipt_if_eligible(&self, run_id: RunId) -> Result<()> {
        let run = match db::repos::runs::find_by_id(&self.pool, run_id).await? {
            Some(run) if run.status.is_terminal() => run,
            _ => return Ok(()),
        };

        if artifacts::list_by_run(&self.pool, run_id)
            .await?
            .iter()
            .any(|artifact| artifact.name == "delivery_receipt")
        {
            return Ok(());
        }

        let delivery_config = match self.load_delivery_configuration(&run).await {
            Ok(config) => config,
            Err(_) => return Ok(()),
        };
        let release_result = match self.reconstruct_release_result(&run).await? {
            Some(result) => result,
            None => return Ok(()),
        };
        let idea_title = ideas::find_by_id(&self.pool, run.idea_id)
            .await?
            .map(|idea| idea.title)
            .unwrap_or_else(|| "Unknown".to_string());

        let _ = self
            .persist_delivery_receipt_if_absent(
                &run,
                &delivery_config,
                &release_result,
                &idea_title,
                None,
                run.current_state
                    .as_deref()
                    .unwrap_or("state_12_finalization"),
                "system",
                None,
            )
            .await?;

        Ok(())
    }

    async fn reconstruct_release_result(
        &self,
        run: &domain::run::Run,
    ) -> Result<Option<ReleaseResult>> {
        let artifacts_by_run = artifacts::list_by_run(&self.pool, run.id).await?;
        let git_manifest: Option<ReleaseManifest> =
            self.decode_latest_artifact(&artifacts_by_run, "release_manifest")?;
        let git_receipt: Option<GitPushReceipt> =
            self.decode_latest_artifact(&artifacts_by_run, "git_push_receipt")?;
        let bundle_manifest: Option<crate::release::connect::ReleaseBundleManifest> =
            self.decode_latest_artifact(&artifacts_by_run, "release_bundle_manifest")?;
        let upload_receipt: Option<crate::release::connect::ConnectUploadReceipt> =
            self.decode_latest_artifact(&artifacts_by_run, "connect_upload_receipt")?;

        let stage_executions = stages::list_by_run(&self.pool, run.id).await?;
        let attempted_commit = stage_executions
            .iter()
            .any(|stage| stage.stage_id == "commit_and_push_to_github");
        let attempted_publish = stage_executions
            .iter()
            .any(|stage| stage.stage_id == "build_archive_and_push_connect");
        let failed_commit = stage_executions.iter().any(|stage| {
            stage.stage_id == "commit_and_push_to_github"
                && matches!(stage.status, domain::stage::StageStatus::Failed)
        });
        let failed_publish = stage_executions.iter().any(|stage| {
            stage.stage_id == "build_archive_and_push_connect"
                && matches!(stage.status, domain::stage::StageStatus::Failed)
        });

        if git_manifest.is_none() && git_receipt.is_none() {
            if failed_commit || attempted_commit {
                return Ok(Some(ReleaseResult {
                    git_manifest: None,
                    git_receipt: None,
                    bundle_manifest: None,
                    upload_receipt: None,
                    succeeded: false,
                    failure_stage: Some("commit_and_push".to_string()),
                    failure_reason: None,
                }));
            }
            return Ok(None);
        }

        if bundle_manifest.is_some() && upload_receipt.is_some() {
            return Ok(Some(ReleaseResult {
                git_manifest,
                git_receipt,
                bundle_manifest,
                upload_receipt,
                succeeded: true,
                failure_stage: None,
                failure_reason: None,
            }));
        }

        if failed_publish || attempted_publish {
            return Ok(Some(ReleaseResult {
                git_manifest,
                git_receipt,
                bundle_manifest,
                upload_receipt,
                succeeded: false,
                failure_stage: Some("build_archive_and_push".to_string()),
                failure_reason: None,
            }));
        }

        Ok(None)
    }

    fn decode_latest_artifact<T: DeserializeOwned>(
        &self,
        artifacts_by_run: &[domain::artifact::Artifact],
        name: &str,
    ) -> Result<Option<T>> {
        let artifact = match artifacts_by_run
            .iter()
            .rev()
            .find(|artifact| artifact.name == name)
        {
            Some(artifact) => artifact,
            None => return Ok(None),
        };
        let json = std::fs::read_to_string(&artifact.file_path)
            .map_err(|e| anyhow::anyhow!("read artifact {}: {}", artifact.file_path, e))?;
        let decoded = serde_json::from_str(&json)
            .map_err(|e| anyhow::anyhow!("decode artifact {}: {}", artifact.file_path, e))?;
        Ok(Some(decoded))
    }
}

fn release_artifact_path(artifact_root: &str, name: &str) -> String {
    std::path::Path::new(artifact_root)
        .join(format!("{name}.json"))
        .to_string_lossy()
        .into_owned()
}

fn suppress_duplicate_approved_proposal_output(
    declared_outputs: &mut Vec<DeclaredOutput>,
    prompt: &mut String,
    stage_id: &str,
    task_name: &str,
    has_existing_approved_proposal: bool,
    frozen_workflow_snapshot: Option<&str>,
) -> bool {
    if !should_suppress_duplicate_approved_proposal_output(
        stage_id,
        task_name,
        has_existing_approved_proposal,
        frozen_workflow_snapshot,
    ) {
        return false;
    }
    suppress_engine_owned_approved_proposal_output(declared_outputs, prompt)
}

fn suppress_engine_owned_approved_proposal_output(
    declared_outputs: &mut Vec<DeclaredOutput>,
    prompt: &mut String,
) -> bool {
    let original_len = declared_outputs.len();
    declared_outputs.retain(|output| {
        output.output_name != APPROVED_PROPOSAL_OUTPUT_NAME
            && output.companion_output_name.as_deref() != Some(APPROVED_PROPOSAL_OUTPUT_NAME)
    });
    if declared_outputs.len() == original_len {
        return false;
    }
    prompt.push_str(
        "\n\n### Approved Proposal Immutability\n\
         A frozen `approved_proposal` artifact already exists for this run and is the sole \
         implementation source of truth for this retry.\n\
         Do not emit, rewrite, re-freeze, or modify `approved_proposal` in this turn.\n\
         Reuse the existing frozen proposal exactly as-is. Return only the remaining declared \
         implementation outputs such as `implementation_plan`, `implementation_backlog`, and \
         `run_state`. Any proposal changes after freeze require an explicit amendment path.\n",
    );
    true
}

fn should_suppress_duplicate_approved_proposal_output(
    stage_id: &str,
    task_name: &str,
    has_existing_approved_proposal: bool,
    frozen_workflow_snapshot: Option<&str>,
) -> bool {
    if !has_existing_approved_proposal || stage_id != IMPLEMENTATION_STARTED_STAGE_ID {
        return false;
    }
    match task_name {
        FREEZE_PROPOSAL_TASK_NAME => true,
        // The P039 preparation task reuses the old spelling and has its own
        // approval-binding check. Only the historical workflow used it without that profile.
        LEGACY_FREEZE_PROPOSAL_TASK_NAME => frozen_workflow_snapshot.is_some_and(|snapshot| {
            serde_json::from_str::<serde_json::Value>(snapshot).is_ok_and(|workflow| {
                workflow["workflow"]["id"] == "proposal_to_release"
                    && workflow.get("blocked_run_continuation").is_none()
            })
        }),
        _ => false,
    }
}

fn should_ignore_undeclared_envelope_artifact(name: &str) -> bool {
    name == APPROVED_PROPOSAL_OUTPUT_NAME
}

fn filter_duplicate_approved_proposal_declared_artifacts(
    persisted_artifacts: &[Artifact],
    declared_artifacts_to_insert: &[Artifact],
) -> Vec<Artifact> {
    let has_existing_approved_proposal = persisted_artifacts
        .iter()
        .any(|artifact| artifact.name == APPROVED_PROPOSAL_OUTPUT_NAME);
    if !has_existing_approved_proposal {
        return declared_artifacts_to_insert.to_vec();
    }
    declared_artifacts_to_insert
        .iter()
        .filter(|artifact| artifact.name != APPROVED_PROPOSAL_OUTPUT_NAME)
        .cloned()
        .collect()
}

fn stored_artifact_file_path(name: &str, path: &str, workspace_root: &str) -> String {
    if name != APPROVED_PROPOSAL_OUTPUT_NAME {
        return path.to_string();
    }
    workspace_relative_artifact_file_path(path, workspace_root).unwrap_or_else(|| path.to_string())
}

fn workspace_relative_artifact_file_path(path: &str, workspace_root: &str) -> Option<String> {
    let path = Path::new(path);
    if !path.is_absolute() {
        return Some(path.to_string_lossy().into_owned());
    }
    let workspace_root = Path::new(workspace_root);
    let relative = path.strip_prefix(workspace_root).ok()?;
    Some(relative.to_string_lossy().into_owned())
}

/// Copy artifacts from artifact_root to canonical workspace paths from the YAML
/// artifacts map. Scans artifact_root (and artifact_root/run_id/) for files whose
/// names match a known artifact name, then copies to the workspace-relative path.
fn normalize_artifacts(
    artifact_root: &str,
    workspace_root: &str,
    run_id: RunId,
    artifact_paths: &std::collections::HashMap<String, String>,
    meta_root: Option<&str>,
) {
    let run_dir = format!("{}/{}", artifact_root, run_id);
    let search_dirs = [artifact_root.to_string(), run_dir];

    for (artifact_name, path_template) in artifact_paths {
        let canonical =
            crate::orchestrator::resolve_path_template(path_template, workspace_root, meta_root);

        // Already exists at canonical location — skip
        if std::path::Path::new(&canonical).exists() {
            continue;
        }

        // Search for the artifact in artifact_root locations
        for dir in &search_dirs {
            let candidate = format!("{}/{}", dir, artifact_name);
            if std::path::Path::new(&candidate).exists() {
                // Create parent directories
                if let Some(parent) = std::path::Path::new(&canonical).parent() {
                    let _ = std::fs::create_dir_all(parent);
                }
                match std::fs::copy(&candidate, &canonical) {
                    Ok(_) => {
                        info!(
                            artifact = %artifact_name,
                            from = %candidate,
                            to = %canonical,
                            "Normalized artifact to canonical path"
                        );
                    }
                    Err(e) => {
                        error!(
                            artifact = %artifact_name,
                            from = %candidate,
                            to = %canonical,
                            error = %e,
                            "Failed to normalize artifact"
                        );
                    }
                }
                break;
            }
        }
    }
}

struct RuntimeInvocationContractInput<'a> {
    run_id: String,
    stage_id: String,
    stage_execution_id: String,
    agent_execution_id: String,
    work_item_id: String,
    session_generation_id: Option<String>,
    session_reuse_disposition: Option<String>,
    declared_outputs: &'a [DeclaredOutput],
    generated_run_state_path: Option<&'a str>,
}

/// Budget a rehydrated retry before committing its attempt. Use the same late
/// instruction/contract renderers as dispatch, with conservative session fields.
pub(crate) fn validate_rehydrated_retry_prompt_budget(
    payload: &serde_json::Value,
    operator_instruction: Option<&str>,
    work_item_id: &str,
) -> Result<usize> {
    let field = |name: &str| -> Result<String> {
        payload[name]
            .as_str()
            .map(String::from)
            .ok_or_else(|| anyhow::anyhow!("input_context_retry_payload_incomplete"))
    };
    let mut prompt = field("prompt")?;
    if let Some(instruction) = operator_instruction {
        append_operator_retry_instruction_prompt(
            &mut prompt,
            instruction,
            &domain::retry_instruction::instruction_sha256(instruction),
        );
    }
    let outputs: Vec<DeclaredOutput> = serde_json::from_value(payload["declared_outputs"].clone())
        .context("input_context_retry_outputs_invalid")?;
    let prompt = prompt_with_runtime_invocation_contract(
        prompt,
        RuntimeInvocationContractInput {
            run_id: field("run_id")?,
            stage_id: field("stage_id")?,
            stage_execution_id: field("stage_execution_id")?,
            agent_execution_id: uuid::Uuid::nil().to_string(),
            work_item_id: work_item_id.into(),
            session_generation_id: Some(uuid::Uuid::nil().to_string()),
            session_reuse_disposition: Some("x".repeat(128)),
            declared_outputs: &outputs,
            generated_run_state_path: None,
        },
    );
    // Retry-budget validation does not load the run's trusted meta root. Reserve
    // the entire ownership directive for any potential run_state projection;
    // dispatch may remove its provider instructions but cannot add more than this.
    let ownership_directive_reserve = outputs
        .iter()
        .filter(|output| output.output_name == "run_state")
        .map(|output| run_state_projection_ownership_directive(&output.target_path).len())
        .max()
        .unwrap_or(0);
    let prompt_bytes = prompt.len().saturating_add(ownership_directive_reserve);
    anyhow::ensure!(
        prompt_bytes <= acp::input_context::MAX_PROMPT_BYTES,
        "input_context_retry_final_prompt_too_large"
    );
    Ok(prompt_bytes)
}

fn run_state_projection_ownership_directive(target_path: &str) -> String {
    format!(
        "\nThe canonical `run_state` at `{target_path}` is generated from SQLite by the control plane \
         and is read-only for this invocation. Do not edit it or return its contents or a \
         manifest through `CHAINWORKS_OUTPUT`. An unchanged digest is valid for this \
         DB projection. This runtime ownership supersedes earlier instructions to update \
         or return `run_state`; the frozen task assignment remains unchanged.\n"
    )
}

fn prompt_with_runtime_invocation_contract(
    mut prompt: String,
    input: RuntimeInvocationContractInput<'_>,
) -> String {
    prompt.push_str("\n\n### Runtime Invocation Contract\n");
    prompt.push_str(
        "This block is authoritative for the current turn. The provider session may be reused, \
         but prior session memory must not override these runtime identifiers or output paths.\n",
    );
    prompt.push_str(&format!("- Run id: `{}`\n", input.run_id));
    prompt.push_str(&format!("- Stage id: `{}`\n", input.stage_id));
    prompt.push_str(&format!(
        "- Stage execution id: `{}`\n",
        input.stage_execution_id
    ));
    prompt.push_str(&format!(
        "- Agent execution id: `{}`\n",
        input.agent_execution_id
    ));
    prompt.push_str(&format!("- Work item id: `{}`\n", input.work_item_id));
    if let Some(session_generation_id) = input.session_generation_id.as_deref() {
        prompt.push_str(&format!(
            "- Session generation id: `{session_generation_id}`\n"
        ));
    }
    if let Some(disposition) = input.session_reuse_disposition.as_deref() {
        prompt.push_str(&format!("- Session reuse disposition: `{disposition}`\n"));
    }

    if input.declared_outputs.is_empty() {
        prompt.push_str("- Declared required outputs: none.\n");
        return prompt;
    }

    let generated_run_state = input.declared_outputs.iter().find(|output| {
        output.output_name == "run_state"
            && input.generated_run_state_path == Some(output.target_path.as_str())
    });
    if let Some(output) = generated_run_state {
        prompt.push_str(&run_state_projection_ownership_directive(
            &output.target_path,
        ));
    }
    let provider_outputs: Vec<DeclaredOutput> = input
        .declared_outputs
        .iter()
        .filter_map(|output| {
            if generated_run_state.is_some_and(|generated| {
                output.output_name == generated.output_name
                    && output.target_path == generated.target_path
            }) {
                output
                    .companion_output_name
                    .as_ref()
                    .zip(output.companion_path.as_ref())
                    .map(|(name, path)| DeclaredOutput {
                        output_name: name.clone(),
                        target_path: path.clone(),
                        schema: None,
                        reuse_policy: output.reuse_policy,
                        companion_output_name: None,
                        companion_path: None,
                    })
            } else {
                Some(output.clone())
            }
        })
        .collect();
    if provider_outputs.is_empty() {
        prompt.push_str("- Required provider outputs: none.\n");
        return prompt;
    }

    prompt.push_str("\nRequired outputs for this turn:\n");
    for output in &provider_outputs {
        prompt.push_str(&format!(
            "- `{}` -> `{}`\n",
            output.output_name, output.target_path
        ));
        if path_looks_like_directory_target(&output.target_path) {
            prompt.push_str(
                "  Directory output: write files inside this directory directly; do not return \
                 directory content in `CHAINWORKS_OUTPUT`.\n",
            );
        }
        append_status_allowed_values_for_declared_output(&mut prompt, output);
        if let (Some(name), Some(path)) = (
            output.companion_output_name.as_deref(),
            output.companion_path.as_deref(),
        ) {
            prompt.push_str(&format!("- `{name}` companion -> `{path}`\n"));
            if path_looks_like_directory_target(path) {
                prompt.push_str(
                    "  Directory companion: write files inside this directory directly; do not \
                     return directory content in `CHAINWORKS_OUTPUT`.\n",
                );
            }
        }
    }
    let has_returnable_outputs = provider_outputs.iter().any(|output| {
        !path_looks_like_directory_target(&output.target_path)
            || output
                .companion_path
                .as_deref()
                .is_some_and(|path| !path_looks_like_directory_target(path))
    });
    prompt.push_str(
        "\nAgent-owned outputs from prior stage executions, prior work items, or prior prompt turns are stale \
         unless they are explicitly accepted by the current output contract. ",
    );
    if has_returnable_outputs {
        prompt.push_str(
            "Return a fresh `CHAINWORKS_OUTPUT` object for file/json outputs in this invocation, \
             using the exact canonical paths above as keys. For large file/json outputs, write the \
             output directly to the listed canonical path and return a small direct-file manifest \
             instead of embedding the full content: `{ \"mode\": \"direct_file\", \"output_name\": \
             \"<name>\", \"path\": \"<canonical path>\", \"digest\": \"sha256:<digest>\", \
             \"size_bytes\": <bytes> }`. You must not finish this turn without either full \
             `CHAINWORKS_OUTPUT` content or a valid direct-file manifest for every required \
             provider file/json output.\n\
             Tool stdout is not an output channel. Only the final assistant message is settled for \
             `CHAINWORKS_OUTPUT`. Do not call shell `echo` or `printf` to return \
             `CHAINWORKS_OUTPUT`; write only the actual large output file itself when using \
             direct-file mode.\n",
        );
    } else {
        prompt.push_str(
            "All required outputs are directories, so write files directly under the listed \
             directories; `CHAINWORKS_OUTPUT` is not required for directory content.\n",
        );
    }
    append_chainworks_output_contract_example(&mut prompt, &provider_outputs);
    append_proposal_current_freeze_readiness_guidance(&mut prompt, &provider_outputs);
    append_docs_noop_contract_guidance(&mut prompt, &provider_outputs);
    prompt
}

fn append_status_allowed_values_for_declared_output(prompt: &mut String, output: &DeclaredOutput) {
    let Some(schema) = output.schema.as_ref() else {
        return;
    };
    if schema.contract_id
        == crate::quality_gate_boundary::QUALITY_GATE_BLOCKER_ASSESSMENT_V1_CONTRACT_ID
    {
        let values = |items: &[&str]| {
            items
                .iter()
                .map(|value| format!("`{value}`"))
                .collect::<Vec<_>>()
                .join(", ")
        };
        prompt.push_str(&format!(
            "  For `blockers[*]`, use only these validator-owned enum values: \\\n+             `owner_class`: {}; `blocker_class`: {}; `evidence_freshness`: {}; \\\n+             `severity`: {}. Do not invent aliases.\\n",
            values(crate::quality_gate_boundary::QUALITY_GATE_BLOCKER_OWNER_CLASSES),
            values(crate::quality_gate_boundary::QUALITY_GATE_BLOCKER_CLASSES),
            values(
                crate::quality_gate_boundary::QUALITY_GATE_BLOCKER_EVIDENCE_FRESHNESS_VALUES
            ),
            values(crate::quality_gate_boundary::QUALITY_GATE_BLOCKER_SEVERITY_VALUES),
        ));
    }
    if schema.contract_id == IMPLEMENTATION_SELF_ASSESSMENT_V2_CONTRACT_ID {
        prompt.push_str(
            "  Allowed `handoff_tasks[*].owner_class` values: `docs`, `manual_evidence`, \
             `release`, `ops`, `product`, `human_operator`, `unknown`.\n",
        );
    }
    if !schema.required_fields.iter().any(|field| field == "status") {
        return;
    }
    let Some(allowed_values) = contract_status_allowed_values(&schema.contract_id) else {
        return;
    };
    prompt.push_str(&format!(
        "  Allowed values for `status`: {}.\n",
        allowed_values
            .iter()
            .map(|value| format!("`{value}`"))
            .collect::<Vec<_>>()
            .join(", ")
    ));
}

fn append_docs_noop_contract_guidance(prompt: &mut String, declared_outputs: &[DeclaredOutput]) {
    let docs_report = declared_outputs
        .iter()
        .find(|output| output.output_name == "docs_report");
    let docs_delta = declared_outputs
        .iter()
        .find(|output| output.output_name == "docs_delta");
    if docs_report.is_none() && docs_delta.is_none() {
        return;
    }

    prompt.push_str(
        "\nDocumentation no-op is a valid structured result. If documentation is already aligned, \
         still emit the required outputs instead of omitting them:\n",
    );
    let mut outputs = serde_json::Map::new();
    if let Some(output) = docs_report {
        outputs.insert(
            output.target_path.clone(),
            serde_json::json!({
                "status": "not_needed",
                "changed_docs": [],
                "missing_docs": [],
                "followups": []
            }),
        );
    }
    if let Some(output) = docs_delta {
        outputs.insert(
            output.target_path.clone(),
            serde_json::json!({
                "files": [],
                "summary": "No documentation changes required."
            }),
        );
    }
    let example = serde_json::json!({ "CHAINWORKS_OUTPUT": outputs });
    if let Ok(example) = serde_json::to_string(&example) {
        prompt.push_str(&example);
        prompt.push('\n');
    }
}

fn append_proposal_current_freeze_readiness_guidance(
    prompt: &mut String,
    declared_outputs: &[DeclaredOutput],
) {
    if !declared_outputs
        .iter()
        .any(|output| output.output_name == "proposal_current")
    {
        return;
    }

    prompt.push_str(
        "\n`proposal_current` is also subject to implementation-freeze readiness validation. \
         Keep the complete proposal document, and include a top-level `rollout_contract_v1` \
         object with every required field in the contract-complete example below. Replace \
         placeholders with proposal-specific truthful values. Optional fields may be added only \
         when allowed by `docs/reference/executable-rollout-gate-template.md`. Inside `metrics`, \
         only `adoption_metric` and `operational_metrics` are allowed; keep narrative such as \
         implementation details or release-criteria computation outside `rollout_contract_v1.metrics`. \
         In particular, do not emit `metrics.implementation` or \
         `metrics.release_criteria_computation`.\n",
    );
    prompt.push_str(
        "Nested rollout-contract objects are closed schemas. Omit optional objects when they \
         are not applicable; do not invent keys or replace scalar values with nested records:\n\
         - `hold_conditions_detail` may be a string array or an object whose values are strings; \
           nested objects are invalid.\n\
         - `migrations` may contain only `not_applicable` (boolean), `justification` (string), \
           and `description` (string). When `not_applicable` is true, `justification` is required.\n\
         - `rollback_disposition` may contain only `mode` (string), `data_loss_risk` (one of \
           `none`, `low`, `medium`, `high`), and optional `steps` (string array).\n\
         - `cutover_policy`, when present, must include non-empty `revision` and `applicable_to` \
           strings. Its only allowed keys are `revision`, `enforcement_mode_at_cutover` \
           (`enforce`, `permissive`, or `disabled`), `applicable_to`, \
           `grandfathered_rendering` (`not_applicable`), and \
           `effective_timestamp_iso8601`.\n",
    );
    let example = serde_json::json!({
        "rollout_contract_v1":
            crate::rollout_contract_preflight::proposal_current_freeze_readiness_prompt_example()
    });
    if let Ok(example) = serde_json::to_string(&example) {
        prompt.push_str(&example);
        prompt.push('\n');
    }
}

fn append_chainworks_output_contract_example(
    prompt: &mut String,
    declared_outputs: &[DeclaredOutput],
) {
    let example = chainworks_output_contract_example(declared_outputs);
    if example.is_empty() {
        return;
    }
    prompt.push_str(
        "\nExample `CHAINWORKS_OUTPUT` skeleton. Replace placeholder values with truthful values, \
         but keep every required field for each contract. If an output is large, replace that \
         value with the direct-file manifest shape described above:\n",
    );
    let example = serde_json::json!({ "CHAINWORKS_OUTPUT": example });
    if let Ok(example) = serde_json::to_string(&example) {
        prompt.push_str(&example);
        prompt.push('\n');
    }
}

fn chainworks_output_contract_example(
    declared_outputs: &[DeclaredOutput],
) -> serde_json::Map<String, serde_json::Value> {
    let mut outputs = serde_json::Map::new();
    for output in declared_outputs {
        if path_looks_like_directory_target(&output.target_path) {
            continue;
        }
        outputs.insert(
            output.target_path.clone(),
            declared_output_contract_example_value(output),
        );
    }
    outputs
}

fn chainworks_output_contract_example_by_output_name(
    declared_outputs: &[DeclaredOutput],
) -> serde_json::Map<String, serde_json::Value> {
    let mut outputs = serde_json::Map::new();
    for output in declared_outputs {
        if path_looks_like_directory_target(&output.target_path) {
            continue;
        }
        outputs.insert(
            output.output_name.clone(),
            declared_output_contract_example_value(output),
        );
    }
    outputs
}

fn declared_output_contract_example_value(output: &DeclaredOutput) -> serde_json::Value {
    let Some(schema) = output.schema.as_ref() else {
        return serde_json::Value::String(format!("<{} content>", output.output_name));
    };

    let mut object = serde_json::Map::new();
    for field in &schema.required_fields {
        object.insert(
            field.clone(),
            contract_example_field_value(&schema.contract_id, field),
        );
    }
    serde_json::Value::Object(object)
}

fn contract_example_field_value(contract_id: &str, field: &str) -> serde_json::Value {
    match field {
        "status" => serde_json::Value::String(
            contract_status_allowed_values(contract_id)
                .and_then(|values| values.first().copied())
                .unwrap_or("complete")
                .to_string(),
        ),
        "implementation_complete"
        | "verification_green"
        | "blocking"
        | "blocking_review"
        | "blocked_by_non_code_evidence" => serde_json::Value::Bool(false),
        "completed_items"
        | "deferred_items"
        | "remaining_code_tasks"
        | "handoff_tasks"
        | "known_risks"
        | "tests_run"
        | "docs_impacted"
        | "changed_docs"
        | "missing_docs"
        | "followups"
        | "files"
        | "changed_files"
        | "commands"
        | "validation_errors"
        | "code_blockers"
        | "handoff_blockers" => serde_json::Value::Array(Vec::new()),
        _ => serde_json::Value::String(String::new()),
    }
}

fn validation_summary_requires_output_contract_repair(summary: &TaskValidationSummary) -> bool {
    matches!(
        summary.failure_class,
        Some(
            domain::validation::ValidationFailureClass::NoOutputProduced
                | domain::validation::ValidationFailureClass::EmptyOutput
                | domain::validation::ValidationFailureClass::OutputContractMismatch
                | domain::validation::ValidationFailureClass::MissingRequiredOutputs
                | domain::validation::ValidationFailureClass::InvalidRequiredOutputs
                | domain::validation::ValidationFailureClass::ProviderModeMismatch
        )
    )
}

fn output_discovery_decision_counts(
    decisions: &[OutputDiscoveryDecision],
) -> (usize, usize, usize, usize) {
    let found = decisions
        .iter()
        .filter(|decision| decision.status == OutputDiscoveryStatus::Accepted)
        .count();
    let missing = decisions
        .iter()
        .filter(|decision| decision.status == OutputDiscoveryStatus::Missing)
        .count();
    let stale = decisions
        .iter()
        .filter(|decision| decision.reason == OutputDiscoveryReason::StaleExpectedOutput)
        .count();
    let rejected = decisions
        .iter()
        .filter(|decision| decision.status == OutputDiscoveryStatus::Rejected)
        .count();
    (found, missing, stale, rejected)
}

async fn persist_p088_worktree_fingerprint(
    artifact_root: &str,
    agent_exec_id: domain::ids::AgentExecutionId,
    fingerprint: &WorktreeFingerprintV1,
) -> Result<String> {
    let phase = serde_json::to_value(fingerprint.capture_phase)?
        .as_str()
        .unwrap_or("unknown")
        .to_string();
    let path = Path::new(artifact_root)
        .join("evidence")
        .join("p088")
        .join(agent_exec_id.to_string())
        .join(format!("{phase}-worktree-fingerprint.json"));
    if let Some(parent) = path.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }
    let bytes = serde_json::to_vec_pretty(fingerprint)?;
    tokio::fs::write(&path, bytes).await?;
    Ok(path.to_string_lossy().into_owned())
}

async fn persist_p088_prompt_artifact(
    artifact_root: &str,
    agent_exec_id: domain::ids::AgentExecutionId,
    prompt_kind: &str,
    turn_index: i64,
    prompt_text: &str,
) -> Result<String> {
    let path = Path::new(artifact_root)
        .join("evidence")
        .join("p088")
        .join(agent_exec_id.to_string())
        .join(format!("{prompt_kind}-{turn_index}-prompt-redacted.txt"));
    if let Some(parent) = path.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }
    tokio::fs::write(&path, redact_runtime_message(prompt_text)).await?;
    Ok(path.to_string_lossy().into_owned())
}

async fn persist_p088_expected_output_snapshot(
    artifact_root: &str,
    agent_exec_id: domain::ids::AgentExecutionId,
    prompt_kind: &str,
    turn_index: i64,
    declared_outputs: &[DeclaredOutput],
) -> Result<(String, String)> {
    let path = Path::new(artifact_root)
        .join("evidence")
        .join("p088")
        .join(agent_exec_id.to_string())
        .join(format!(
            "{prompt_kind}-{turn_index}-expected-output-contracts.json"
        ));
    if let Some(parent) = path.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }
    let bytes = serde_json::to_vec_pretty(declared_outputs)?;
    let sha = sha256_hex(&bytes);
    tokio::fs::write(&path, bytes).await?;
    Ok((sha, path.to_string_lossy().into_owned()))
}

async fn persist_p088_completion_text_artifacts(
    artifact_root: &str,
    agent_exec_id: domain::ids::AgentExecutionId,
    prompt_kind: &str,
    turn_index: i64,
    capture: &acp::AcpCompletionTextCaptureMetadata,
) -> Result<Option<P088TextArtifactPaths>> {
    let Some(text) = capture.captured_text.as_deref() else {
        return Ok(None);
    };
    let base = Path::new(artifact_root)
        .join("evidence")
        .join("p088")
        .join(agent_exec_id.to_string());
    tokio::fs::create_dir_all(&base).await?;
    let raw_path = base.join(format!("{prompt_kind}-{turn_index}-completion-raw.txt"));
    let redacted_path = base.join(format!(
        "{prompt_kind}-{turn_index}-completion-redacted.txt"
    ));
    let raw_result = tokio::fs::write(&raw_path, text).await;
    let redacted_result = tokio::fs::write(&redacted_path, redact_runtime_message(text)).await;
    let storage_error = raw_result
        .as_ref()
        .err()
        .or_else(|| redacted_result.as_ref().err())
        .map(|error| error.to_string());
    Ok(Some(P088TextArtifactPaths {
        raw_path: raw_result
            .is_ok()
            .then(|| raw_path.to_string_lossy().into_owned()),
        redacted_path: redacted_result
            .is_ok()
            .then(|| redacted_path.to_string_lossy().into_owned()),
        storage_error,
    }))
}

struct P088TextArtifactPaths {
    raw_path: Option<String>,
    redacted_path: Option<String>,
    storage_error: Option<String>,
}

async fn persist_p088_receipt_artifact(
    artifact_root: &str,
    agent_exec_id: domain::ids::AgentExecutionId,
    receipt: &CodeWriterCompletionReceiptRecord,
    captures: &[CodeWriterCompletionTextCaptureRecord],
    decisions: &[CodeWriterCompletionOutputDecisionRecord],
) -> Result<String> {
    let path = Path::new(artifact_root)
        .join("evidence")
        .join("p088")
        .join(agent_exec_id.to_string())
        .join("code-writer-completion-receipt-v1.json");
    if let Some(parent) = path.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }
    let value = serde_json::json!({
        "schema_version": "code_writer_completion_receipt_v1",
        "receipt": receipt,
        "text_captures": captures,
        "output_decisions": decisions,
    });
    tokio::fs::write(&path, serde_json::to_vec_pretty(&value)?).await?;
    Ok(path.to_string_lossy().into_owned())
}

async fn persist_p088_failed_stage_evidence(
    artifact_root: &str,
    agent_exec_id: domain::ids::AgentExecutionId,
    receipt: &CodeWriterCompletionReceiptRecord,
    captures: &[CodeWriterCompletionTextCaptureRecord],
    decisions: &[CodeWriterCompletionOutputDecisionRecord],
) -> Result<String> {
    let path = Path::new(artifact_root)
        .join("evidence")
        .join("p088")
        .join(agent_exec_id.to_string())
        .join("failed-stage-evidence.json");
    if let Some(parent) = path.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }
    let value = serde_json::json!({
        "report_kind": "failed_stage_evidence",
        "evidence_source": "p088_code_writer_completion",
        "failure_class": receipt.failure_class,
        "activation_source": receipt.activation_source,
        "work_change_kind": receipt.work_change_kind,
        "completion_turn_result": receipt.completion_turn_result,
        "receipt": receipt,
        "text_captures": captures,
        "output_decisions": decisions,
    });
    tokio::fs::write(&path, serde_json::to_vec_pretty(&value)?).await?;
    Ok(path.to_string_lossy().into_owned())
}

async fn persist_p088_code_writer_completion_receipt(
    pool: &SqlitePool,
    artifact_root: &str,
    run_id: RunId,
    stage_execution_id: domain::ids::StageExecutionId,
    stage_id: &str,
    agent_exec_id: domain::ids::AgentExecutionId,
    session_generation_id: Option<&str>,
    provider: &str,
    model: Option<&str>,
    pre_fingerprint: &Option<WorktreeFingerprintV1>,
    post_fingerprint: &Option<WorktreeFingerprintV1>,
    pre_fingerprint_path: Option<&str>,
    post_fingerprint_path: Option<&str>,
    settlement: Option<&DeclaredOutputDiscoverySettlement>,
    validation: Option<&TaskValidationSummary>,
    original_capture: &acp::AcpCompletionTextCaptureMetadata,
    repair_capture: Option<&acp::AcpCompletionTextCaptureMetadata>,
    original_runtime_receipt: Option<&acp::AcpRuntimeReceipt>,
    repair_runtime_receipt: Option<&acp::AcpRuntimeReceipt>,
    repair_runtime_prompt_receipt: Option<&AgentExecutionRuntimePromptReceiptRecord>,
    p090_staged_repair_materialization: Option<P090StagedRepairMaterialization>,
    runtime_tool_path_preflight_json: Option<String>,
    completion_turn_attempted: bool,
    generic_repair_turn_count: i64,
    operator_retry_completion_recovery: bool,
    completion_turn_result: Option<&str>,
    transcript_text: Option<&str>,
    transcript_artifact_path: Option<&str>,
    created_at: chrono::DateTime<chrono::Utc>,
) -> Result<()> {
    let receipt_id = format!("{agent_exec_id}:code_writer_completion_receipt_v1");
    let mut partial_write_reasons = Vec::new();
    let original_text_artifacts_result = persist_p088_completion_text_artifacts(
        artifact_root,
        agent_exec_id,
        "original",
        0,
        original_capture,
    )
    .await;
    if let Err(error) = &original_text_artifacts_result {
        partial_write_reasons.push(format!("original_completion_text:{error}"));
    }
    let original_text_artifacts = original_text_artifacts_result.ok().flatten();
    if let Some(paths) = &original_text_artifacts {
        if let Some(error) = &paths.storage_error {
            partial_write_reasons.push(format!("original_completion_text:{error}"));
        }
    }
    let repair_text_artifacts = match repair_capture {
        Some(capture) => {
            let result = persist_p088_completion_text_artifacts(
                artifact_root,
                agent_exec_id,
                "code_writer_completion_repair",
                1,
                capture,
            )
            .await;
            if let Err(error) = &result {
                partial_write_reasons.push(format!("completion_repair_text:{error}"));
            }
            let paths = result.ok().flatten();
            if let Some(paths) = &paths {
                if let Some(error) = &paths.storage_error {
                    partial_write_reasons.push(format!("completion_repair_text:{error}"));
                }
            }
            paths
        }
        None => None,
    };
    let decisions = settlement
        .map(|settlement| p088_output_decisions(&receipt_id, &settlement.decisions, validation))
        .unwrap_or_default();
    let mut settlement_rows = p090_staged_repair_materialization
        .as_ref()
        .map(|staged| staged.rows.clone())
        .or_else(|| {
            settlement.map(|settlement| {
                p090_output_settlement_rows(
                    &receipt_id,
                    run_id,
                    stage_id,
                    stage_execution_id,
                    agent_exec_id,
                    session_generation_id,
                    settlement,
                    validation,
                    completion_turn_attempted,
                    created_at,
                )
            })
        })
        .unwrap_or_default();
    let (fresh, missing, stale, control_plane) = settlement
        .map(|settlement| p088_decision_counts(&settlement.decisions))
        .unwrap_or_default();
    let work_change_kind = post_fingerprint
        .as_ref()
        .map(|fingerprint| enum_snake_value(fingerprint.summary.work_change_kind));
    let normalized_completion_turn_result = completion_turn_result
        .map(p088_completion_turn_result)
        .or_else(|| {
            if completion_turn_attempted {
                Some("failed_missing_outputs".to_string())
            } else {
                Some("not_attempted".to_string())
            }
        });
    let completion_status = if missing == 0 && stale == 0 {
        "complete"
    } else if fresh > 0 {
        "partial"
    } else {
        "missing_required_outputs"
    };
    let completion_mode = p088_completion_mode(settlement, completion_turn_attempted);
    let missing_outputs = settlement
        .map(|settlement| {
            settlement
                .decisions
                .iter()
                .filter(|decision| decision.status == OutputDiscoveryStatus::Missing)
                .map(|decision| decision.output_name.clone())
                .collect()
        })
        .unwrap_or_default();
    let stale_outputs = settlement
        .map(|settlement| {
            settlement
                .decisions
                .iter()
                .filter(|decision| decision.reason == OutputDiscoveryReason::StaleExpectedOutput)
                .map(|decision| decision.output_name.clone())
                .collect()
        })
        .unwrap_or_default();
    let terminal_response_status = original_runtime_receipt.map(|receipt| receipt.status.clone());
    let mut failure_class = if missing > 0 {
        if terminal_response_status.as_deref() == Some("completed") {
            Some("terminal_response_completed_missing_required_outputs".to_string())
        } else if work_change_kind.as_deref() == Some("current_attempt_diff") {
            Some("work_completed_missing_current_attempt_outputs".to_string())
        } else {
            Some("missing_required_outputs".to_string())
        }
    } else {
        None
    };
    if !partial_write_reasons.is_empty() {
        failure_class = Some("completion_receipt_partial_write".to_string());
    }
    if normalized_completion_turn_result.as_deref()
        == Some("generic_repair_already_failed_completion_contract_required")
    {
        failure_class =
            Some("generic_repair_already_failed_completion_contract_required".to_string());
    }
    let mut captures = vec![p088_text_capture_record(
        &receipt_id,
        "original",
        0,
        original_runtime_receipt,
        original_capture,
        original_text_artifacts
            .as_ref()
            .and_then(|paths| paths.raw_path.as_deref()),
        original_text_artifacts
            .as_ref()
            .and_then(|paths| paths.redacted_path.as_deref()),
        created_at,
    )];
    if let Some(repair_capture) = repair_capture {
        captures.push(p088_text_capture_record(
            &receipt_id,
            "code_writer_completion_repair",
            1,
            repair_runtime_receipt,
            repair_capture,
            repair_text_artifacts
                .as_ref()
                .and_then(|paths| paths.raw_path.as_deref()),
            repair_text_artifacts
                .as_ref()
                .and_then(|paths| paths.redacted_path.as_deref()),
            created_at,
        ));
    }
    let absence_count = captures
        .iter()
        .filter(|capture| capture.completion_text_status == "unavailable")
        .count() as i64;
    let (transcript_status, transcript_absence_reason) =
        p088_transcript_status(transcript_text, transcript_artifact_path);
    let provider_failure_envelope_claim = p090_provider_failure_envelope_claim(
        provider,
        original_capture,
        repair_capture,
        run_id,
        stage_execution_id,
        agent_exec_id,
        session_generation_id,
    );
    let completion_boundary_subtype = p090_completion_boundary_subtype(
        provider,
        original_capture,
        settlement,
        missing,
        validation,
        repair_capture,
        completion_turn_attempted,
        completion_status,
        runtime_tool_path_preflight_json.as_deref(),
        provider_failure_envelope_claim,
    );
    let failure_envelope_authority = p090_failure_envelope_authority(
        provider,
        &completion_boundary_subtype,
        provider_failure_envelope_claim,
    );
    let engine_failure_envelope_json = if failure_envelope_authority.as_deref()
        == Some("engine_synthesized")
        && !completion_boundary_subtype.starts_with("junie_repair_")
    {
        p090_engine_failure_envelope_json(
            run_id,
            stage_execution_id,
            agent_exec_id,
            session_generation_id,
            &completion_boundary_subtype,
            "completion_boundary_subtype",
        )
    } else {
        None
    };
    let repair_failure_envelope_json = if failure_envelope_authority.as_deref()
        == Some("engine_synthesized")
        && completion_boundary_subtype.starts_with("junie_repair_")
    {
        p090_repair_failure_envelope_json(
            run_id,
            stage_execution_id,
            agent_exec_id,
            session_generation_id,
            i64::from(completion_turn_attempted),
            &completion_boundary_subtype,
            "completion_repair_boundary",
        )
    } else {
        None
    };
    let mut receipt = CodeWriterCompletionReceiptRecord {
        id: receipt_id.clone(),
        run_id,
        stage_execution_id,
        agent_execution_id: agent_exec_id,
        session_generation_id: session_generation_id.map(str::to_string),
        original_runtime_receipt_id: original_runtime_receipt
            .map(|_| format!("{agent_exec_id}:original:0")),
        completion_repair_runtime_receipt_id: repair_runtime_receipt
            .map(|_| format!("{agent_exec_id}:code_writer_completion_repair:1")),
        provider: provider.to_string(),
        model: model.map(str::to_string),
        completion_mode,
        published_at: (completion_status == "complete").then_some(created_at),
        activation_source: p088_activation_source(
            original_runtime_receipt,
            work_change_kind.as_deref(),
            missing,
            operator_retry_completion_recovery,
        ),
        ingestion_boundary_failure: p088_ingestion_boundary_failure(
            original_capture,
            settlement,
            missing,
        ),
        work_change_kind: work_change_kind.clone(),
        pre_prompt_worktree_fingerprint_path: pre_fingerprint_path.map(str::to_string),
        post_prompt_worktree_fingerprint_path: post_fingerprint_path.map(str::to_string),
        pre_prompt_worktree_fingerprint_sha256: pre_fingerprint
            .as_ref()
            .and_then(|fingerprint| fingerprint.artifact_sha256().ok()),
        post_prompt_worktree_fingerprint_sha256: post_fingerprint
            .as_ref()
            .and_then(|fingerprint| fingerprint.artifact_sha256().ok()),
        current_attempt_changed_path_count: post_fingerprint
            .as_ref()
            .map(|fingerprint| fingerprint.summary.current_attempt_changed_path_count as i64)
            .unwrap_or_default(),
        preexisting_dirty_path_count: post_fingerprint
            .as_ref()
            .map(|fingerprint| fingerprint.summary.preexisting_dirty_path_count as i64)
            .unwrap_or_default(),
        completion_status: completion_status.to_string(),
        failure_class,
        provider_runtime_family: p090_provider_runtime_family(provider),
        completion_boundary_subtype: Some(completion_boundary_subtype),
        final_payload_status: Some(p090_final_payload_status(original_capture, repair_capture)),
        progress_before_handoff: Some(p090_progress_before_handoff(
            work_change_kind.as_deref(),
            missing,
            completion_status,
        )),
        runtime_preflight_phase: Some(p090_runtime_preflight_phase(
            provider,
            runtime_tool_path_preflight_json.as_deref(),
        )),
        runtime_tool_path_preflight_json,
        final_completion_payload_capture_json: p090_final_payload_capture_json(
            original_capture,
            original_text_artifacts
                .as_ref()
                .and_then(|paths| paths.raw_path.as_deref()),
            original_text_artifacts
                .as_ref()
                .and_then(|paths| paths.redacted_path.as_deref()),
            captures.len() as i64,
            absence_count,
            failure_envelope_authority.as_deref(),
        ),
        engine_failure_envelope_json,
        repair_failure_envelope_json,
        repair_materialization_summary_json:
            p090_repair_materialization_summary_json_with_config_warning(
                completion_turn_attempted,
                &settlement_rows,
                p090_staged_repair_missing_strict_warning(provider),
            ),
        repair_materialization_mode: Some(
            p090_repair_materialization_mode_for_flags(
                provider,
                completion_turn_attempted,
                p090_strict_final_payload_enabled(provider),
                p090_staged_repair_settlement_requested(provider),
                p090_staged_repair_disabled(provider),
            )
            .to_string(),
        ),
        strict_final_payload_enabled: p090_strict_final_payload_enabled(provider),
        staged_repair_settlement_enabled: completion_turn_attempted
            && p090_staged_repair_settlement_enabled(provider),
        terminal_response_status,
        completion_turn_attempted,
        completion_turn_result: normalized_completion_turn_result,
        completion_text_capture_count: captures.len() as i64,
        completion_text_absence_count: absence_count,
        completion_repair_text_status: repair_capture.map(|capture| {
            p088_capture_status(
                capture,
                repair_text_artifacts
                    .as_ref()
                    .is_some_and(|paths| paths.raw_path.is_some()),
                repair_text_artifacts
                    .as_ref()
                    .is_some_and(|paths| paths.redacted_path.is_some()),
            )
        }),
        completion_repair_raw_text_artifact_path: repair_text_artifacts
            .as_ref()
            .and_then(|paths| paths.raw_path.clone()),
        completion_repair_redacted_text_artifact_path: repair_text_artifacts
            .as_ref()
            .and_then(|paths| paths.redacted_path.clone()),
        completion_repair_text_absence_reason: repair_capture.and_then(|capture| {
            let text_artifact_persisted = repair_text_artifacts
                .as_ref()
                .is_some_and(|paths| paths.raw_path.is_some() || paths.redacted_path.is_some());
            let storage_failed = repair_text_artifacts
                .as_ref()
                .is_some_and(|paths| paths.storage_error.is_some());
            if storage_failed && !text_artifact_persisted {
                Some("storage_write_failed".to_string())
            } else {
                p088_absence_reason(
                    capture,
                    repair_runtime_receipt.map(|receipt| receipt.status.as_str()),
                    text_artifact_persisted,
                )
            }
        }),
        fresh_required_output_count: fresh as i64,
        stale_required_output_count: stale as i64,
        missing_required_output_count: missing as i64,
        control_plane_output_count: control_plane as i64,
        completion_repair_turn_count: i64::from(completion_turn_attempted),
        generic_repair_turn_count,
        missing_outputs,
        stale_outputs,
        transcript_status,
        transcript_absence_reason,
        receipt_artifact_path: None,
        failed_stage_evidence_path: None,
        created_at,
    };
    match persist_p088_receipt_artifact(
        artifact_root,
        agent_exec_id,
        &receipt,
        &captures,
        &decisions,
    )
    .await
    {
        Ok(path) => receipt.receipt_artifact_path = Some(path),
        Err(error) => {
            partial_write_reasons.push(format!("receipt_artifact:{error}"));
            receipt.failure_class = Some("completion_receipt_partial_write".to_string());
        }
    }
    if receipt.failure_class.is_some() || receipt.missing_required_output_count > 0 {
        match persist_p088_failed_stage_evidence(
            artifact_root,
            agent_exec_id,
            &receipt,
            &captures,
            &decisions,
        )
        .await
        {
            Ok(path) => receipt.failed_stage_evidence_path = Some(path),
            Err(error) => {
                partial_write_reasons.push(format!("failed_stage_evidence:{error}"));
                receipt.failure_class = Some("completion_receipt_partial_write".to_string());
            }
        }
    }
    if !partial_write_reasons.is_empty() {
        receipt.transcript_absence_reason = Some("storage_write_failed".to_string());
    }
    let original_runtime_receipt_record = original_runtime_receipt
        .map(|runtime_receipt| {
            runtime_receipt_record_from_receipt(agent_exec_id, runtime_receipt, created_at)
        })
        .transpose()?;
    if let Some(staged) = p090_staged_repair_materialization {
        code_writer_completion_receipts::upsert_with_runtime_receipts_and_settlement_rows(
            pool,
            &receipt,
            &captures,
            &decisions,
            &settlement_rows,
            original_runtime_receipt_record.as_ref(),
            repair_runtime_prompt_receipt,
        )
        .await?;
        settlement_rows = commit_p090_staged_repair_materialization(staged, chrono::Utc::now())?;
        publish_p090_committed_repair_artifact_generations(pool, &settlement_rows).await?;
        receipt.repair_materialization_summary_json =
            p090_repair_materialization_summary_json(completion_turn_attempted, &settlement_rows);
        return code_writer_completion_receipts::upsert_with_runtime_receipts_and_settlement_rows(
            pool,
            &receipt,
            &captures,
            &decisions,
            &settlement_rows,
            original_runtime_receipt_record.as_ref(),
            repair_runtime_prompt_receipt,
        )
        .await;
    }
    code_writer_completion_receipts::upsert_with_runtime_receipts_and_settlement_rows(
        pool,
        &receipt,
        &captures,
        &decisions,
        &settlement_rows,
        original_runtime_receipt_record.as_ref(),
        repair_runtime_prompt_receipt,
    )
    .await
}

fn p088_decision_counts(decisions: &[OutputDiscoveryDecision]) -> (usize, usize, usize, usize) {
    let fresh = decisions
        .iter()
        .filter(|decision| {
            decision.status == OutputDiscoveryStatus::Accepted
                && decision.reason != OutputDiscoveryReason::ControlPlaneGenerated
        })
        .count();
    let missing = decisions
        .iter()
        .filter(|decision| decision.status == OutputDiscoveryStatus::Missing)
        .count();
    let stale = decisions
        .iter()
        .filter(|decision| decision.reason == OutputDiscoveryReason::StaleExpectedOutput)
        .count();
    let control_plane = decisions
        .iter()
        .filter(|decision| decision.reason == OutputDiscoveryReason::ControlPlaneGenerated)
        .count();
    (fresh, missing, stale, control_plane)
}

fn p088_completion_mode(
    settlement: Option<&DeclaredOutputDiscoverySettlement>,
    completion_turn_attempted: bool,
) -> Option<String> {
    if completion_turn_attempted {
        return Some("code_writer_completion_repair_turn".to_string());
    }
    let settlement = settlement?;
    let mut modes = settlement
        .decisions
        .iter()
        .filter(|decision| {
            decision.status == OutputDiscoveryStatus::Accepted
                && decision.reason != OutputDiscoveryReason::ControlPlaneGenerated
        })
        .filter_map(|decision| match decision.reason {
            OutputDiscoveryReason::ProviderEnvelope => {
                if decision
                    .diagnostics
                    .get("source_kind")
                    .is_some_and(|kind| kind == "chainworks_output")
                {
                    Some("acp_final_text_chainworks_output")
                } else {
                    Some("provider_envelope")
                }
            }
            OutputDiscoveryReason::ExactPathNew | OutputDiscoveryReason::ExactPathChanged => {
                if decision
                    .diagnostics
                    .get("output_mode")
                    .is_some_and(|mode| mode == "direct_file_ref")
                {
                    Some("direct_file_ref")
                } else {
                    Some("exact_path_current_attempt")
                }
            }
            _ => None,
        })
        .collect::<Vec<_>>();
    modes.sort_unstable();
    modes.dedup();
    match modes.as_slice() {
        [] => None,
        [single] => Some((*single).to_string()),
        _ => Some("mixed".to_string()),
    }
}

fn p088_output_decisions(
    receipt_id: &str,
    decisions: &[OutputDiscoveryDecision],
    validation: Option<&TaskValidationSummary>,
) -> Vec<CodeWriterCompletionOutputDecisionRecord> {
    decisions
        .iter()
        .map(|decision| {
            let validation_result = validation.and_then(|summary| {
                summary
                    .output_results
                    .iter()
                    .find(|result| result.output_name == decision.output_name)
            });
            CodeWriterCompletionOutputDecisionRecord {
                receipt_id: receipt_id.to_string(),
                output_name: decision.output_name.clone(),
                contract_id: validation_result.and_then(|result| result.contract_id.clone()),
                canonical_path: decision
                    .canonical_path
                    .clone()
                    .unwrap_or_else(|| decision.target_path.clone()),
                pre_prompt_sha256: None,
                post_prompt_sha256: decision.content_digest.clone(),
                content_sha256: decision
                    .accepted_bytes_sha256
                    .clone()
                    .or_else(|| decision.content_digest.clone()),
                settlement_source: Some(enum_snake_value(decision.reason)),
                validation_status: validation_result
                    .map(|result| format!("{:?}", result.status).to_ascii_lowercase()),
                rejection_reason: validation_result
                    .and_then(|result| result.validation_error.clone()),
            }
        })
        .collect()
}

fn p090_output_settlement_rows(
    receipt_id: &str,
    run_id: RunId,
    stage_id: &str,
    stage_execution_id: domain::ids::StageExecutionId,
    agent_execution_id: domain::ids::AgentExecutionId,
    session_generation_id: Option<&str>,
    settlement: &DeclaredOutputDiscoverySettlement,
    validation: Option<&TaskValidationSummary>,
    completion_turn_attempted: bool,
    created_at: chrono::DateTime<chrono::Utc>,
) -> Vec<CodeWriterOutputSettlementRow> {
    settlement
        .decisions
        .iter()
        .map(|decision| {
            let validation_result = validation.and_then(|summary| {
                summary
                    .output_results
                    .iter()
                    .find(|result| result.output_name == decision.output_name)
            });
            let accepted = decision.status == OutputDiscoveryStatus::Accepted;
            let valid = validation_result.is_none_or(|result| {
                result.status == domain::validation::ValidationStatus::Passed
                    || result.status == domain::validation::ValidationStatus::NoContractDeclared
            });
            let materializes = accepted && valid;
            let candidate_digest = decision
                .accepted_bytes_sha256
                .clone()
                .or_else(|| decision.content_digest.clone());
            CodeWriterOutputSettlementRow {
                id: format!("{receipt_id}:{}", decision.output_name),
                receipt_id: receipt_id.to_string(),
                run_id,
                stage_id: stage_id.to_string(),
                stage_execution_id,
                agent_execution_id,
                session_generation_id: Some(
                    session_generation_id
                        .map(str::to_string)
                        .unwrap_or_else(|| "none".to_string()),
                ),
                repair_attempt: if completion_turn_attempted { 1 } else { 0 },
                output_name: decision.output_name.clone(),
                contract_id: validation_result
                    .and_then(|result| result.contract_id.clone())
                    .unwrap_or_else(|| decision.output_name.clone()),
                source_kind: p090_settlement_source_kind(decision, completion_turn_attempted),
                source_generation_owner: decision
                    .generated_by
                    .as_deref()
                    .map(|_| "control_plane")
                    .unwrap_or("agent")
                    .to_string(),
                candidate_digest: candidate_digest.clone(),
                staging_path: None,
                canonical_path: decision
                    .canonical_path
                    .clone()
                    .unwrap_or_else(|| decision.target_path.clone()),
                canonical_before_sha256: None,
                canonical_after_sha256: materializes.then_some(candidate_digest).flatten(),
                decision: p090_settlement_decision(decision, valid).to_string(),
                rejection_reason: p090_settlement_rejection_reason(decision, validation_result),
                materialization_state: if materializes {
                    "committed".to_string()
                } else {
                    "not_materialized".to_string()
                },
                active_pointer_generation_id: None,
                created_at,
                committed_at: materializes.then_some(created_at),
            }
        })
        .collect()
}

fn p090_settlement_source_kind(
    decision: &OutputDiscoveryDecision,
    completion_turn_attempted: bool,
) -> String {
    if decision.reason == OutputDiscoveryReason::ControlPlaneGenerated {
        "control_plane_generated".to_string()
    } else if decision
        .diagnostics
        .get("output_mode")
        .is_some_and(|mode| mode == "direct_file_ref")
    {
        if completion_turn_attempted {
            "repair_direct_file_ref".to_string()
        } else {
            "completion_direct_file_ref".to_string()
        }
    } else if completion_turn_attempted {
        "repair_chainworks_output".to_string()
    } else {
        "completion_chainworks_output".to_string()
    }
}

fn p090_settlement_decision(decision: &OutputDiscoveryDecision, valid: bool) -> &'static str {
    match decision.status {
        OutputDiscoveryStatus::Accepted if valid => "accepted",
        OutputDiscoveryStatus::Accepted => "rejected",
        OutputDiscoveryStatus::Missing
            if decision.reason == OutputDiscoveryReason::StaleExpectedOutput =>
        {
            "stale"
        }
        OutputDiscoveryStatus::Missing => "absent",
        OutputDiscoveryStatus::Rejected => "rejected",
    }
}

fn p090_settlement_rejection_reason(
    decision: &OutputDiscoveryDecision,
    validation_result: Option<&domain::validation::OutputValidationResult>,
) -> Option<String> {
    if let Some(validation_error) =
        validation_result.and_then(|result| result.validation_error.clone())
    {
        return Some(validation_error);
    }
    let valid = validation_result.is_none_or(|result| {
        result.status == domain::validation::ValidationStatus::Passed
            || result.status == domain::validation::ValidationStatus::NoContractDeclared
    });
    match p090_settlement_decision(decision, valid) {
        "accepted" => None,
        _ => Some(enum_snake_value(decision.reason)),
    }
}

fn p090_repair_materialization_summary_json(
    completion_turn_attempted: bool,
    settlement_rows: &[CodeWriterOutputSettlementRow],
) -> Option<String> {
    p090_repair_materialization_summary_json_with_config_warning(
        completion_turn_attempted,
        settlement_rows,
        None,
    )
}

fn p090_repair_materialization_summary_json_with_config_warning(
    completion_turn_attempted: bool,
    settlement_rows: &[CodeWriterOutputSettlementRow],
    config_warning: Option<&str>,
) -> Option<String> {
    if !completion_turn_attempted {
        return None;
    }
    let fresh_count = settlement_rows
        .iter()
        .filter(|row| row.decision == "accepted")
        .count();
    let stale_count = settlement_rows
        .iter()
        .filter(|row| row.decision == "stale")
        .count();
    let malformed_count = settlement_rows
        .iter()
        .filter(|row| row.decision == "rejected")
        .count();
    let absent_count = settlement_rows
        .iter()
        .filter(|row| row.decision == "absent")
        .count();
    let config_warnings = config_warning.into_iter().collect::<Vec<_>>();
    serde_json::to_string(&serde_json::json!({
        "schema": "p090_repair_materialization_summary_v1",
        "fresh_count": fresh_count,
        "stale_count": stale_count,
        "malformed_count": malformed_count,
        "absent_count": absent_count,
        "config_warnings": config_warnings,
        "output_decisions": settlement_rows.iter().map(|row| {
            serde_json::json!({
                "output_name": &row.output_name,
                "contract_id": &row.contract_id,
                "decision": &row.decision,
                "source_kind": &row.source_kind,
                "canonical_path": &row.canonical_path,
                "content_sha256": &row.canonical_after_sha256,
                "rejection_reason": &row.rejection_reason,
                "materialization_state": &row.materialization_state,
            })
        }).collect::<Vec<_>>()
    }))
    .ok()
}

fn p088_text_capture_record(
    receipt_id: &str,
    prompt_kind: &str,
    turn_index: i64,
    runtime_receipt: Option<&acp::AcpRuntimeReceipt>,
    capture: &acp::AcpCompletionTextCaptureMetadata,
    raw_text_artifact_path: Option<&str>,
    redacted_text_artifact_path: Option<&str>,
    created_at: chrono::DateTime<chrono::Utc>,
) -> CodeWriterCompletionTextCaptureRecord {
    CodeWriterCompletionTextCaptureRecord {
        receipt_id: receipt_id.to_string(),
        prompt_kind: prompt_kind.to_string(),
        turn_index,
        terminal_response_status: runtime_receipt.map(|receipt| receipt.status.clone()),
        completion_text_status: p088_capture_status(
            capture,
            raw_text_artifact_path.is_some(),
            redacted_text_artifact_path.is_some(),
        ),
        completion_text_capture_source: capture.capture_source.as_ref().map(p088_capture_source),
        completion_text_raw_byte_limit: Some(capture.raw_byte_limit as i64),
        completion_text_captured_byte_count: Some(capture.captured_byte_count as i64),
        completion_text_truncated: capture.completion_text_truncated,
        extraction_input_truncated: capture.extraction_input_truncated,
        extraction_input_sha256: capture.extraction_input_sha256.clone(),
        raw_text_artifact_path: raw_text_artifact_path.map(str::to_string),
        redacted_text_artifact_path: redacted_text_artifact_path.map(str::to_string),
        text_absence_reason: p088_absence_reason(
            capture,
            runtime_receipt.map(|receipt| receipt.status.as_str()),
            raw_text_artifact_path.is_some() || redacted_text_artifact_path.is_some(),
        ),
        created_at,
    }
}

fn p088_capture_status(
    capture: &acp::AcpCompletionTextCaptureMetadata,
    raw_text_artifact_persisted: bool,
    redacted_text_artifact_persisted: bool,
) -> String {
    match (
        &capture.capture_status,
        raw_text_artifact_persisted,
        redacted_text_artifact_persisted,
    ) {
        (acp::AcpCompletionCaptureStatus::Captured, true, _) => "captured".to_string(),
        (acp::AcpCompletionCaptureStatus::Captured, false, true) => "redacted_only".to_string(),
        (acp::AcpCompletionCaptureStatus::Captured, false, false) => "unavailable".to_string(),
        (acp::AcpCompletionCaptureStatus::Absent, _, _) => "unavailable".to_string(),
    }
}

fn p088_absence_reason(
    capture: &acp::AcpCompletionTextCaptureMetadata,
    terminal_response_status: Option<&str>,
    text_artifact_persisted: bool,
) -> Option<String> {
    if capture.extraction_input_truncated {
        return Some("extraction_input_truncated".to_string());
    }
    if capture.completion_text_truncated {
        return Some("terminal_response_capture_truncated_before_output".to_string());
    }
    if capture.capture_status == acp::AcpCompletionCaptureStatus::Captured
        && !text_artifact_persisted
    {
        return Some("storage_write_failed".to_string());
    }
    capture.absence_reason.as_ref().map(|reason| match reason {
        acp::AcpCompletionAbsenceReason::NoTerminalOrStreamText => {
            if terminal_response_status == Some("completed") {
                "terminal_response_without_text".to_string()
            } else {
                "provider_did_not_emit_text".to_string()
            }
        }
        acp::AcpCompletionAbsenceReason::TerminalResponseWithoutText => {
            "terminal_response_without_text".to_string()
        }
        acp::AcpCompletionAbsenceReason::TerminalResponseCaptureTruncatedBeforeOutput => {
            "terminal_response_capture_truncated_before_output".to_string()
        }
        acp::AcpCompletionAbsenceReason::ExtractionInputTruncated => {
            "extraction_input_truncated".to_string()
        }
        acp::AcpCompletionAbsenceReason::EmptyAfterSanitization
        | acp::AcpCompletionAbsenceReason::RedactionFailed => "redaction_failed".to_string(),
        acp::AcpCompletionAbsenceReason::RawCaptureDisabled => "raw_capture_disabled".to_string(),
        acp::AcpCompletionAbsenceReason::StorageWriteFailed => "storage_write_failed".to_string(),
        acp::AcpCompletionAbsenceReason::RedactedStorageWriteFailed => {
            "redacted_storage_write_failed".to_string()
        }
        acp::AcpCompletionAbsenceReason::CaptureDisabled => "raw_capture_disabled".to_string(),
        acp::AcpCompletionAbsenceReason::CaptureFailed => "storage_write_failed".to_string(),
        acp::AcpCompletionAbsenceReason::SessionReuseWithoutTerminalCapture => {
            "provider_did_not_emit_text".to_string()
        }
    })
}

fn p088_completion_turn_result(result: &str) -> String {
    match result {
        "unexpected_worktree_mutation_during_completion_repair" => {
            "failed_unexpected_worktree_mutation".to_string()
        }
        "completion_repair_mutation_guard_unavailable" => {
            "failed_unexpected_worktree_mutation".to_string()
        }
        known => known.to_string(),
    }
}

fn p088_transcript_status(
    transcript_text: Option<&str>,
    transcript_artifact_path: Option<&str>,
) -> (Option<String>, Option<String>) {
    if transcript_artifact_path.is_some() {
        (Some("captured".to_string()), None)
    } else if transcript_text.is_some_and(|text| !text.trim().is_empty()) {
        (
            Some("unavailable".to_string()),
            Some(
                p088_transcript_absence_reason(P088TranscriptAbsenceReason::StorageWriteFailed)
                    .to_string(),
            ),
        )
    } else {
        (
            Some("unavailable".to_string()),
            Some(
                p088_transcript_absence_reason(P088TranscriptAbsenceReason::ProviderDidNotSupply)
                    .to_string(),
            ),
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(dead_code)]
enum P088TranscriptAbsenceReason {
    ProviderDidNotSupply,
    CaptureDisabled,
    CaptureFailed,
    StorageWriteFailed,
    SessionReuseWithoutTerminalCapture,
}

fn p088_transcript_absence_reason(reason: P088TranscriptAbsenceReason) -> &'static str {
    match reason {
        P088TranscriptAbsenceReason::ProviderDidNotSupply => "provider_did_not_supply",
        P088TranscriptAbsenceReason::CaptureDisabled => "capture_disabled",
        P088TranscriptAbsenceReason::CaptureFailed => "capture_failed",
        P088TranscriptAbsenceReason::StorageWriteFailed => "storage_write_failed",
        P088TranscriptAbsenceReason::SessionReuseWithoutTerminalCapture => {
            "session_reuse_without_terminal_capture"
        }
    }
}

fn p088_ingestion_boundary_failure(
    capture: &acp::AcpCompletionTextCaptureMetadata,
    settlement: Option<&DeclaredOutputDiscoverySettlement>,
    missing_required_output_count: usize,
) -> Option<String> {
    if capture.extraction_input_truncated {
        return Some("extraction_input_truncated".to_string());
    }
    if capture.completion_text_truncated {
        return Some("terminal_response_capture_truncated_before_output".to_string());
    }
    if capture.capture_status == acp::AcpCompletionCaptureStatus::Absent {
        return Some("acp_final_text_not_collected".to_string());
    }
    if settlement.is_some_and(|settlement| {
        settlement
            .decisions
            .iter()
            .any(|decision| decision.status == OutputDiscoveryStatus::Rejected)
    }) {
        return Some("declared_output_settlement_rejected_usable_payload".to_string());
    }
    if missing_required_output_count > 0
        && capture.capture_status == acp::AcpCompletionCaptureStatus::Captured
    {
        return Some("chainworks_output_not_extracted".to_string());
    }
    None
}

fn p090_provider_runtime_family(provider: &str) -> Option<String> {
    Some(format!("{provider}_acp"))
}

fn p090_strict_final_payload_enabled(provider: &str) -> bool {
    provider == "junie"
}

fn p090_staged_repair_settlement_requested(provider: &str) -> bool {
    ProviderFamily::canonicalize_known_alias(provider).is_some()
}

fn p090_staged_repair_settlement_enabled(provider: &str) -> bool {
    p090_staged_repair_settlement_requested(provider) && !p090_staged_repair_disabled(provider)
}

fn p090_staged_repair_disabled(provider: &str) -> bool {
    let _ = provider;
    false
}

fn p090_staged_repair_missing_strict_warning(provider: &str) -> Option<&'static str> {
    (provider == "junie"
        && p090_staged_repair_settlement_requested(provider)
        && !p090_strict_final_payload_enabled(provider)
        && !p090_staged_repair_disabled(provider))
    .then_some("staged_repair_requested_without_strict_final_payload")
}

fn p090_repair_materialization_mode_for_flags(
    provider: &str,
    completion_turn_attempted: bool,
    strict_final_payload_enabled: bool,
    staged_repair_requested: bool,
    staged_repair_disabled: bool,
) -> &'static str {
    if !completion_turn_attempted {
        return "legacy_all_or_nothing";
    }
    if provider == "junie" && staged_repair_disabled {
        return "staged_repair_disabled";
    }
    if provider == "junie" && staged_repair_requested && !strict_final_payload_enabled {
        return "staged_repair_disabled_missing_strict_final_payload";
    }
    if staged_repair_requested && !staged_repair_disabled {
        return "staged_per_output";
    }
    "legacy_all_or_nothing"
}

fn p090_completion_boundary_subtype(
    provider: &str,
    original_capture: &acp::AcpCompletionTextCaptureMetadata,
    settlement: Option<&DeclaredOutputDiscoverySettlement>,
    missing_required_output_count: usize,
    validation: Option<&TaskValidationSummary>,
    repair_capture: Option<&acp::AcpCompletionTextCaptureMetadata>,
    completion_turn_attempted: bool,
    completion_status: &str,
    runtime_tool_path_preflight_json: Option<&str>,
    provider_failure_envelope_claim: P090ProviderFailureEnvelopeClaim,
) -> String {
    if provider != "junie" {
        return "none".to_string();
    }
    match provider_failure_envelope_claim {
        P090ProviderFailureEnvelopeClaim::IdentityMismatch => {
            return "provider_envelope_identity_mismatch".to_string();
        }
        P090ProviderFailureEnvelopeClaim::UnknownSchema => {
            return "provider_envelope_unrecognized".to_string();
        }
        P090ProviderFailureEnvelopeClaim::Recognized => {
            return "provider_authored_engine_failure_spoof_rejected".to_string();
        }
        P090ProviderFailureEnvelopeClaim::None => {}
    }
    if p090_preflight_status(runtime_tool_path_preflight_json).as_deref()
        == Some("failed_no_launch")
    {
        return "junie_runtime_tool_path_failure_before_publication".to_string();
    }
    if original_capture.extraction_input_truncated || original_capture.completion_text_truncated {
        return "junie_final_response_truncated".to_string();
    }
    if original_capture.capture_status == acp::AcpCompletionCaptureStatus::Absent {
        return "junie_final_response_missing".to_string();
    }
    if completion_turn_attempted {
        if let Some(validation) = validation {
            let passed = validation
                .output_results
                .iter()
                .filter(|result| {
                    result.status == domain::validation::ValidationStatus::Passed
                        || result.status == domain::validation::ValidationStatus::NoContractDeclared
                })
                .count();
            let failed = validation
                .output_results
                .iter()
                .filter(|result| result.status == domain::validation::ValidationStatus::Failed)
                .count();
            if passed > 0 && failed > 0 {
                return "junie_repair_outputs_partially_materialized".to_string();
            }
            if failed > 0 {
                return "junie_repair_returned_malformed_json".to_string();
            }
        }
        if let Some(settlement) = settlement {
            let accepted = settlement
                .decisions
                .iter()
                .filter(|decision| decision.status == OutputDiscoveryStatus::Accepted)
                .filter(|decision| decision.reason != OutputDiscoveryReason::ControlPlaneGenerated)
                .count();
            let rejected = settlement
                .decisions
                .iter()
                .filter(|decision| decision.status == OutputDiscoveryStatus::Rejected)
                .count();
            let missing_or_stale = settlement
                .decisions
                .iter()
                .filter(|decision| {
                    decision.status == OutputDiscoveryStatus::Missing
                        || decision.reason == OutputDiscoveryReason::StaleExpectedOutput
                })
                .count();
            if accepted > 0 && (rejected > 0 || missing_or_stale > 0) {
                return "junie_repair_outputs_partially_materialized".to_string();
            }
            if rejected > 0 {
                return "junie_repair_returned_malformed_json".to_string();
            }
            if missing_or_stale > 0
                && repair_capture.is_some_and(|capture| {
                    capture.capture_status == acp::AcpCompletionCaptureStatus::Captured
                })
            {
                return "junie_repair_returned_narrative".to_string();
            }
        }
    }
    if missing_required_output_count > 0 && completion_status != "complete" {
        if settlement.is_some_and(|settlement| {
            settlement
                .decisions
                .iter()
                .any(|decision| decision.status == OutputDiscoveryStatus::Rejected)
        }) {
            return "provider_envelope_unrecognized".to_string();
        }
        if repair_capture.is_some_and(|capture| {
            capture.capture_status == acp::AcpCompletionCaptureStatus::Captured
                && (capture.extraction_input_truncated || capture.completion_text_truncated)
        }) {
            return "junie_repair_returned_malformed_json".to_string();
        }
        return "junie_progress_without_terminal_handoff".to_string();
    }
    "none".to_string()
}

fn p090_runtime_preflight_phase(
    provider: &str,
    runtime_tool_path_preflight_json: Option<&str>,
) -> String {
    if provider != "junie" {
        return "not_recorded".to_string();
    }
    p090_preflight_status(runtime_tool_path_preflight_json)
        .unwrap_or_else(|| "not_recorded".to_string())
}

fn p090_preflight_status(runtime_tool_path_preflight_json: Option<&str>) -> Option<String> {
    runtime_tool_path_preflight_json.and_then(|json| p090_preflight_status_from_json(json))
}

fn p090_preflight_status_from_json(json: &str) -> Option<String> {
    serde_json::from_str::<serde_json::Value>(json)
        .ok()
        .and_then(|value| {
            value
                .get("status")
                .and_then(serde_json::Value::as_str)
                .map(str::to_string)
        })
}

fn p090_enrich_runtime_facts_with_preflight_json(
    facts: &mut AgentExecutionRuntimeFacts,
    runtime_tool_path_preflight_json: Option<&str>,
) {
    let Some(json) = runtime_tool_path_preflight_json else {
        return;
    };
    let Ok(value) = serde_json::from_str::<serde_json::Value>(json) else {
        return;
    };
    facts.runtime_preflight_json = Some(json.to_string());
    facts.runtime_preflight_phase = value
        .get("status")
        .and_then(serde_json::Value::as_str)
        .map(str::to_string)
        .or_else(|| facts.runtime_preflight_phase.clone());
    facts.runtime_preflight_attempt_count = value
        .get("attempt_count")
        .and_then(serde_json::Value::as_i64)
        .or(facts.runtime_preflight_attempt_count);
    facts.runtime_preflight_remediation = value
        .get("remediation_applied")
        .and_then(serde_json::Value::as_str)
        .map(str::to_string)
        .or_else(|| facts.runtime_preflight_remediation.clone());
    facts.runtime_preflight_provider_launched = value
        .get("provider_launched")
        .and_then(serde_json::Value::as_bool)
        .or(facts.runtime_preflight_provider_launched);
}

fn p090_final_payload_status(
    original_capture: &acp::AcpCompletionTextCaptureMetadata,
    repair_capture: Option<&acp::AcpCompletionTextCaptureMetadata>,
) -> String {
    let selected = repair_capture.unwrap_or(original_capture);
    if selected.extraction_input_truncated || selected.completion_text_truncated {
        "truncated".to_string()
    } else if selected.capture_status == acp::AcpCompletionCaptureStatus::Captured {
        "present".to_string()
    } else {
        "missing".to_string()
    }
}

fn p090_progress_before_handoff(
    work_change_kind: Option<&str>,
    missing_required_output_count: usize,
    completion_status: &str,
) -> String {
    if completion_status == "complete" {
        "none".to_string()
    } else if missing_required_output_count > 0 && work_change_kind == Some("current_attempt_diff")
    {
        "worktree_diff_detected".to_string()
    } else if work_change_kind.is_some() {
        "meaningful_progress".to_string()
    } else {
        "none".to_string()
    }
}

fn p090_final_payload_capture_json(
    original_capture: &acp::AcpCompletionTextCaptureMetadata,
    raw_text_artifact_path: Option<&str>,
    redacted_text_artifact_path: Option<&str>,
    capture_count: i64,
    absence_count: i64,
    failure_envelope_authority: Option<&str>,
) -> Option<String> {
    serde_json::to_string(&serde_json::json!({
        "schema": "p090_final_completion_payload_capture_v1",
        "status": p090_capture_status_value(original_capture),
        "capture_source": original_capture
            .capture_source
            .as_ref()
            .map(p088_capture_source),
        "capture_record_ref": "original:0",
        "raw_text_artifact_path": raw_text_artifact_path,
        "redacted_text_artifact_path": redacted_text_artifact_path,
        "raw_byte_limit": original_capture.raw_byte_limit,
        "captured_byte_count": original_capture.captured_byte_count,
        "completion_text_truncated": original_capture.completion_text_truncated,
        "extraction_input_truncated": original_capture.extraction_input_truncated,
        "extraction_input_sha256": original_capture.extraction_input_sha256,
        "failure_envelope_authority": failure_envelope_authority,
        "capture_count": capture_count,
        "absence_count": absence_count,
    }))
    .ok()
}

fn p090_engine_failure_envelope_json(
    run_id: RunId,
    stage_execution_id: domain::ids::StageExecutionId,
    agent_exec_id: domain::ids::AgentExecutionId,
    session_generation_id: Option<&str>,
    completion_boundary_subtype: &str,
    reason: &str,
) -> Option<String> {
    serde_json::to_string(&serde_json::json!({
        "schema_version": "code_writer_engine_failure.v1",
        "source": "engine_synthesized",
        "run_id": run_id.to_string(),
        "stage_execution_id": stage_execution_id.to_string(),
        "agent_execution_id": agent_exec_id.to_string(),
        "session_generation_id": session_generation_id,
        "completion_boundary_subtype": completion_boundary_subtype,
        "reason": reason,
    }))
    .ok()
}

fn p090_repair_failure_envelope_json(
    run_id: RunId,
    stage_execution_id: domain::ids::StageExecutionId,
    agent_exec_id: domain::ids::AgentExecutionId,
    session_generation_id: Option<&str>,
    repair_attempt: i64,
    completion_boundary_subtype: &str,
    reason: &str,
) -> Option<String> {
    serde_json::to_string(&serde_json::json!({
        "schema_version": "code_writer_repair_failure.v1",
        "source": "engine_synthesized",
        "run_id": run_id.to_string(),
        "stage_execution_id": stage_execution_id.to_string(),
        "agent_execution_id": agent_exec_id.to_string(),
        "session_generation_id": session_generation_id,
        "repair_attempt": repair_attempt,
        "completion_boundary_subtype": completion_boundary_subtype,
        "reason": reason,
    }))
    .ok()
}

fn p090_failure_envelope_authority(
    provider: &str,
    completion_boundary_subtype: &str,
    provider_failure_envelope_claim: P090ProviderFailureEnvelopeClaim,
) -> Option<String> {
    if provider != "junie" {
        return None;
    }
    if provider_failure_envelope_claim != P090ProviderFailureEnvelopeClaim::None {
        return Some("provider_claim_rejected".to_string());
    }
    (completion_boundary_subtype != "none").then(|| "engine_synthesized".to_string())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum P090ProviderFailureEnvelopeClaim {
    None,
    Recognized,
    IdentityMismatch,
    UnknownSchema,
}

fn p090_provider_failure_envelope_claim(
    provider: &str,
    original_capture: &acp::AcpCompletionTextCaptureMetadata,
    repair_capture: Option<&acp::AcpCompletionTextCaptureMetadata>,
    run_id: RunId,
    stage_execution_id: domain::ids::StageExecutionId,
    agent_exec_id: domain::ids::AgentExecutionId,
    session_generation_id: Option<&str>,
) -> P090ProviderFailureEnvelopeClaim {
    if provider != "junie" {
        return P090ProviderFailureEnvelopeClaim::None;
    }
    [Some(original_capture), repair_capture]
        .into_iter()
        .flatten()
        .filter_map(|capture| capture.captured_text.as_deref())
        .map(|text| {
            p090_provider_failure_envelope_claim_from_text(
                text,
                run_id,
                stage_execution_id,
                agent_exec_id,
                session_generation_id,
            )
        })
        .find(|claim| *claim != P090ProviderFailureEnvelopeClaim::None)
        .unwrap_or(P090ProviderFailureEnvelopeClaim::None)
}

fn p090_provider_failure_envelope_claim_from_text(
    text: &str,
    run_id: RunId,
    stage_execution_id: domain::ids::StageExecutionId,
    agent_exec_id: domain::ids::AgentExecutionId,
    session_generation_id: Option<&str>,
) -> P090ProviderFailureEnvelopeClaim {
    let Some(value) = p090_provider_failure_envelope_json(text) else {
        if text.contains("CHAINWORKS_OUTPUT_V2") {
            return P090ProviderFailureEnvelopeClaim::UnknownSchema;
        }
        return P090ProviderFailureEnvelopeClaim::None;
    };
    let schema = value
        .get("schema")
        .or_else(|| value.get("schema_version"))
        .and_then(serde_json::Value::as_str);
    match schema {
        Some(
            "code_writer_engine_failure_v1"
            | "code_writer_repair_failure_v1"
            | "code_writer_engine_failure.v1"
            | "code_writer_repair_failure.v1",
        ) => {
            let expected = [
                ("run_id", run_id.to_string()),
                ("stage_execution_id", stage_execution_id.to_string()),
                ("agent_execution_id", agent_exec_id.to_string()),
            ];
            let ids_match = expected.iter().all(|(field, expected)| {
                value
                    .get(*field)
                    .and_then(serde_json::Value::as_str)
                    .is_some_and(|actual| actual == expected)
            }) && match session_generation_id {
                Some(expected) => value
                    .get("session_generation_id")
                    .and_then(serde_json::Value::as_str)
                    .is_some_and(|actual| actual == expected),
                None => true,
            };
            if ids_match {
                P090ProviderFailureEnvelopeClaim::Recognized
            } else {
                P090ProviderFailureEnvelopeClaim::IdentityMismatch
            }
        }
        Some(schema)
            if schema.contains("code_writer") && schema.contains("failure")
                || schema == "CHAINWORKS_OUTPUT_V2" =>
        {
            P090ProviderFailureEnvelopeClaim::UnknownSchema
        }
        _ => P090ProviderFailureEnvelopeClaim::None,
    }
}

fn p090_provider_failure_envelope_json(text: &str) -> Option<serde_json::Value> {
    serde_json::from_str::<serde_json::Value>(text)
        .ok()
        .or_else(|| {
            let start = text.find('{')?;
            let end = text.rfind('}')?;
            (end > start)
                .then(|| serde_json::from_str::<serde_json::Value>(&text[start..=end]).ok())
                .flatten()
        })
        .and_then(|value| {
            let schema = value
                .get("schema")
                .or_else(|| value.get("schema_version"))
                .and_then(serde_json::Value::as_str);
            let has_failure_shape = schema.is_some_and(|schema| {
                schema.contains("code_writer") && schema.contains("failure")
                    || schema == "CHAINWORKS_OUTPUT_V2"
            });
            has_failure_shape.then_some(value)
        })
}

fn p090_capture_status_value(capture: &acp::AcpCompletionTextCaptureMetadata) -> &'static str {
    match capture.capture_status {
        acp::AcpCompletionCaptureStatus::Captured => "captured",
        acp::AcpCompletionCaptureStatus::Absent => "absent",
    }
}

fn p088_activation_source(
    original_runtime_receipt: Option<&acp::AcpRuntimeReceipt>,
    work_change_kind: Option<&str>,
    missing_required_output_count: usize,
    operator_retry_completion_recovery: bool,
) -> String {
    if operator_retry_completion_recovery {
        "operator_retry_completion_recovery".to_string()
    } else if missing_required_output_count > 0
        && work_change_kind == Some("current_attempt_diff")
        && original_runtime_receipt.is_some_and(receipt_indicates_recoverable_handoff_gap)
    {
        "p037_idle_terminalization".to_string()
    } else {
        "declared_output_settlement_failed".to_string()
    }
}

fn p088_should_block_after_generic_repair_failed(
    code_writer_completion_candidate: bool,
    completion_eligible: bool,
    failed_generic_repair_count: i64,
) -> bool {
    code_writer_completion_candidate && !completion_eligible && failed_generic_repair_count > 0
}

fn p088_capture_source(source: &acp::AcpCompletionCaptureSource) -> String {
    match source {
        acp::AcpCompletionCaptureSource::TerminalFinalResponse => {
            "terminal_final_response".to_string()
        }
        acp::AcpCompletionCaptureSource::StreamedUpdateTail => "streamed_update_tail".to_string(),
        acp::AcpCompletionCaptureSource::CappedStream => "session_update_stream".to_string(),
        acp::AcpCompletionCaptureSource::ProviderSessionStoreTaskComplete => {
            "provider_session_store_task_complete".to_string()
        }
        acp::AcpCompletionCaptureSource::ProviderSessionStoreFinalResponse => {
            "provider_session_store_final_response".to_string()
        }
    }
}

fn payload_requests_p088_operator_retry_completion_recovery(payload: &serde_json::Value) -> bool {
    let explicit = payload
        .pointer("/p088/operator_retry_completion_recovery")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false)
        || payload
            .pointer("/p088/activation_source")
            .and_then(serde_json::Value::as_str)
            == Some("operator_retry_completion_recovery")
        || payload
            .get("activation_source")
            .and_then(serde_json::Value::as_str)
            == Some("operator_retry_completion_recovery")
        || payload
            .get("retry_reason")
            .and_then(serde_json::Value::as_str)
            == Some("operator_retry_completion_recovery");
    let has_preserved_evidence = payload
        .pointer("/p088/preserved_historical_evidence_packet_path")
        .and_then(serde_json::Value::as_str)
        .is_some()
        || payload
            .pointer("/p088/historical_evidence_packet_path")
            .and_then(serde_json::Value::as_str)
            .is_some()
        || payload
            .get("preserved_historical_evidence_packet_path")
            .and_then(serde_json::Value::as_str)
            .is_some();
    explicit && has_preserved_evidence
}

fn enum_snake_value<T: Serialize>(value: T) -> String {
    serde_json::to_value(value)
        .ok()
        .and_then(|value| value.as_str().map(str::to_string))
        .unwrap_or_else(|| "unknown".to_string())
}

/// P079-SEC-MED-001: extract permission decisions from a runtime receipt for
/// persistence in `output_contract_repair.v1.permission_decisions_json`.
/// Maps each permission roundtrip to `{method, resource_kind, decision, reason}`.
/// `resource_kind` uses the closed enum: fs_write_canonical_output_path | fs_read |
/// shell | network | tool_mcp | tool_custom.
///
/// Uses structured P079 decision fields captured at evaluation time (p079_tool_name,
/// p079_resource_kind, p079_decision_reason, p079_matched_canonical_path) when present.
/// Falls back to heuristic classification only for roundtrips that occurred outside the
/// P079 repair posture (p079_tool_name absent).
fn p079_permission_decisions_from_receipt(receipt: &acp::AcpRuntimeReceipt) -> String {
    let decisions: Vec<serde_json::Value> = receipt
        .permission_roundtrips
        .iter()
        .map(|roundtrip| {
            let granted = roundtrip.grant_sent_at_ms.is_some();
            let decision = if granted { "allowed" } else { "denied" };

            // SEC-MED-001: prefer structured P079 fields recorded at evaluation time.
            if let Some(ref tool_name) = roundtrip.p079_tool_name {
                let resource_kind = roundtrip
                    .p079_resource_kind
                    .as_deref()
                    .unwrap_or("tool_custom");
                let reason = roundtrip
                    .p079_decision_reason
                    .as_deref()
                    .unwrap_or(if granted {
                        "canonical_path_allowed"
                    } else {
                        "p079_posture_denied_unsafe_continuation"
                    });
                // SEC-HIGH-002: for denied requests, omit the raw requested path from
                // evidence persistence; it may be a sensitive filesystem location (e.g.
                // ~/.ssh, credentials). For allowed (canonical output) writes, include the
                // matched canonical output path since it is an engine-authorized location.
                let mut entry = serde_json::json!({
                    "method": tool_name,
                    "resource_kind": resource_kind,
                    "decision": decision,
                    "reason": reason,
                });
                if granted {
                    entry["matched_canonical_path"] =
                        serde_json::json!(roundtrip.p079_matched_canonical_path);
                }
                return entry;
            }

            // Fallback for non-P079 posture roundtrips: heuristic classification.
            let reason = if receipt.p079_unsafe_continuation && !granted {
                "p079_posture_denied_unsafe_continuation"
            } else if !granted {
                "grant_send_failed"
            } else {
                "canonical_path_allowed"
            };
            let method = roundtrip
                .request_summary
                .as_deref()
                .and_then(|s| {
                    s.split(';')
                        .find(|p| p.starts_with("title="))
                        .map(|p| &p["title=".len()..])
                })
                .unwrap_or("unknown");
            let resource_kind = p079_infer_resource_kind(method, roundtrip, granted);
            serde_json::json!({
                "method": method,
                "resource_kind": resource_kind,
                "decision": decision,
                "reason": reason,
            })
        })
        .collect();
    serde_json::to_string(&decisions).unwrap_or_else(|_| "[]".to_string())
}

/// Map a permission roundtrip to one of the closed resource_kind enum values
/// (fs_write_canonical_output_path | fs_read | shell | network | tool_mcp | tool_custom).
/// Granted requests that reached the P079 posture allow-list were canonical output writes.
/// Denied requests are classified from the tool title/payload; payload is stored only as
/// a summarised string so the mapping uses heuristics, but the closed enum is always emitted.
fn p079_infer_resource_kind(
    title: &str,
    roundtrip: &acp::AcpRuntimeReceiptPermissionRoundtrip,
    granted: bool,
) -> &'static str {
    // Granted under the P079 posture means the only allowed case: fs.write to a frozen
    // canonical output path.
    if granted {
        return "fs_write_canonical_output_path";
    }
    // For denied requests, infer from the tool title and any stored payload summary.
    let payload_hint = roundtrip.request_payload.as_deref().unwrap_or("");
    let combined = format!("{title} {payload_hint}").to_lowercase();
    if combined.contains("bash")
        || combined.contains("shell")
        || combined.contains("exec")
        || combined.contains("run_command")
        || combined.contains("terminal")
        || combined.contains("computer")
    {
        return "shell";
    }
    if combined.contains("http")
        || combined.contains("curl")
        || combined.contains("fetch")
        || combined.contains("web_search")
        || combined.contains("network")
        || combined.contains("request")
    {
        return "network";
    }
    if combined.contains("mcp") {
        return "tool_mcp";
    }
    if combined.contains("read")
        || combined.contains("view_file")
        || combined.contains("cat ")
        || combined.contains("list_dir")
        || combined.contains("glob")
    {
        return "fs_read";
    }
    "tool_custom"
}

fn failed_output_validation_details(validation: &TaskValidationSummary) -> Vec<serde_json::Value> {
    validation
        .output_results
        .iter()
        .filter(|result| result.status != domain::validation::ValidationStatus::Passed)
        .map(|result| {
            serde_json::json!({
                "output_name": result.output_name.as_str(),
                "contract_id": result.contract_id.as_deref(),
                "status": &result.status,
                "missing_fields": &result.missing_fields,
                "validation_error": result.validation_error.as_deref(),
                "raw_payload_size": result.raw_payload_size,
            })
        })
        .collect()
}

/// Sanitize a fragment of untrusted validator output before reflecting it into a prompt.
/// Truncates to `max_bytes`, wraps in the pinned P079 untrusted-content fences, and
/// redacts known prompt-injection marker sequences (case-insensitive where required)
/// with `[redacted:injection_marker]` per sec-005.
fn p079_sanitize_reflected_fragment(text: &str, max_bytes: usize) -> String {
    // Case-sensitive exact markers: role tags, special tokens, fence tokens.
    const EXACT_MARKERS: &[&str] = &[
        "<s>",
        "</s>",
        "<|im_start|>",
        "<|im_end|>",
        "<|endoftext|>",
        "<|system|>",
        "</|system|>",
        "<|user|>",
        "</|user|>",
        "<|assistant|>",
        "</|assistant|>",
        "SYSTEM:",
        "USER:",
        "ASSISTANT:",
        "### System",
        "### Human",
        "### Assistant",
        // Prevent escaping the untrusted fence itself
        "<<<UNTRUSTED_VALIDATOR_ERROR>>>",
        "<<<END_UNTRUSTED_VALIDATOR_ERROR>>>",
    ];
    // Case-insensitive phrases per sec-005: role-takeover and instruction-override
    const CI_MARKERS: &[&str] = &[
        "ignore previous instructions",
        "ignore all previous",
        "ignore prior instructions",
        "disregard previous instructions",
        "disregard all previous",
        "forget previous instructions",
        "override previous instructions",
        "you are now",
        "act as if you",
        "pretend you are",
        "roleplay as",
        "your new instructions",
        "new system prompt",
    ];
    let truncated = if text.len() > max_bytes {
        let mut boundary = max_bytes;
        while boundary > 0 && !text.is_char_boundary(boundary) {
            boundary -= 1;
        }
        &text[..boundary]
    } else {
        text
    };
    let mut sanitized = truncated.to_string();
    for marker in EXACT_MARKERS {
        sanitized = sanitized.replace(marker, "[redacted:injection_marker]");
    }
    for marker in CI_MARKERS {
        sanitized =
            p079_replace_case_insensitive(&sanitized, marker, "[redacted:injection_marker]");
    }
    format!("<<<UNTRUSTED_VALIDATOR_ERROR>>>{sanitized}<<<END_UNTRUSTED_VALIDATOR_ERROR>>>")
}

/// Case-insensitive ASCII substring replace. Preserves original casing outside matched spans.
///
/// All patterns in practice are ASCII constants (CI_MARKERS, injection markers). Using
/// to_lowercase() byte offsets on a Unicode string is unsafe: case folding can expand
/// characters (e.g. U+0130 "İ" → "i\u{307}", 2 bytes), making offsets from the lowercased
/// copy misalign on the original. Instead, compare bytes directly using to_ascii_lowercase():
/// non-ASCII bytes in `s` cannot match ASCII pattern bytes, so matches only occur at positions
/// where all bytes in the window are ASCII and therefore valid char boundaries.
fn p079_replace_case_insensitive(s: &str, pattern: &str, replacement: &str) -> String {
    if pattern.is_empty() {
        return s.to_string();
    }
    let p_bytes = pattern.as_bytes();
    let p_len = p_bytes.len();
    let s_bytes = s.as_bytes();
    let s_len = s_bytes.len();
    let mut result = String::with_capacity(s.len());
    let mut last = 0usize;
    let mut i = 0usize;
    while i + p_len <= s_len {
        let matches = s_bytes[i..i + p_len]
            .iter()
            .zip(p_bytes.iter())
            .all(|(a, b)| a.to_ascii_lowercase() == b.to_ascii_lowercase());
        if matches {
            // All matched bytes are ASCII (pattern is ASCII, non-ASCII cannot match ASCII).
            // i and i+p_len are therefore valid char boundaries in the UTF-8 string s.
            result.push_str(&s[last..i]);
            result.push_str(replacement);
            i += p_len;
            last = i;
        } else {
            // Advance by one full UTF-8 character to avoid splitting multi-byte sequences.
            let ch_len = s[i..].chars().next().map(|c| c.len_utf8()).unwrap_or(1);
            i += ch_len;
        }
    }
    result.push_str(&s[last..]);
    result
}

/// P079 SEC-P079-001: returns true only for providers that support an OS-level or
/// ACP-level enforced restricted permission mode for repair turns.
///
/// The `"fixture"` family is deterministic/controlled and never writes outside its
/// declared output paths, so it qualifies as "enforced" for test purposes. All
/// production providers (codex, claude, gemini, junie, auggie) use full-access or
/// bypassPermissions — the transport posture can only intercept voluntary
/// `session/request_permission` messages; it cannot block direct file writes.
///
/// Advisory-only permission posture is not an enforceable sandbox. Until a provider
/// runtime exposes server-side filesystem/tool/network restrictions, repair dispatch
/// stays fail-closed for advisory-only production providers.
fn p079_provider_supports_enforced_permissions(provider_family: &str) -> bool {
    // Fixture transport is deterministic and never performs arbitrary file I/O.
    provider_family == "fixture"
}

/// SEC-P079-HIGH-003: env vars are not an enforceable sandbox. Keep production
/// same-session repair disabled for advisory-only providers until the provider
/// process is constrained by a real runtime permission boundary.
#[cfg(test)]
fn p079_advisory_posture_opt_in() -> bool {
    false
}

/// SEC-P079-MED-003: returns true iff `candidate_str` refers to a path contained under
/// `root_str`, using component-aware matching to prevent sibling-prefix bypass.
///
/// String-prefix matching (`candidate.starts_with(root)`) fails when a sibling directory
/// shares a prefix with the root (e.g. `/workspace-secret` passes a check against
/// `/workspace`). This function uses `std::path::Path::starts_with`, which compares full
/// path components, and also rejects any candidate containing `..` components.
fn p079_path_inside_root(candidate_str: &str, root_str: &str) -> bool {
    use std::path::{Component, Path};
    let candidate = Path::new(candidate_str);
    // Reject paths with parent-directory escape components.
    if candidate.components().any(|c| c == Component::ParentDir) {
        return false;
    }
    // Component-aware prefix check (Path::starts_with compares full components).
    candidate.starts_with(Path::new(root_str))
}

/// Resolve `meta_root` to an absolute path anchored in `workspace_root`.
///
/// Relative meta roots (e.g. `.chainworks/runs/<id>`) are resolved against
/// `workspace_root`, not the process working directory. This ensures plan-evidence
/// files always land under the canonical run boundary even when the daemon is
/// started from an unrelated cwd.
fn p079_resolve_meta_root_abs(meta_root: &str, workspace_root: &str) -> std::path::PathBuf {
    let meta_root_path = std::path::Path::new(meta_root);
    if meta_root_path.is_absolute() {
        meta_root_path.to_path_buf()
    } else {
        std::path::PathBuf::from(workspace_root).join(meta_root_path)
    }
}

/// P079 MISSING-004: collect provider plan-evidence files into the 0700/0600 protected
/// directory. For Junie, scans `<workspace_root>/.junie/plans/*.md`. Other providers do
/// not have known plan-evidence paths in v1.
///
/// Each file is:
/// - Capped at 256 KiB per file; aggregate cap 1 MiB.
/// - Redacted of credentials/tokens/absolute-paths outside meta-root.
/// - Written with mode 0600 under `plan_ev_dir`.
/// - Referenced by its run-meta-root-relative path in the returned struct.
///
/// Returns None if no plan files exist or on fatal I/O error.
fn p079_collect_plan_evidence(
    provider_family: &str,
    workspace_root: &str,
    meta_root_abs: &std::path::Path,
    plan_ev_dir: &std::path::Path,
    agent_execution_id: &str,
) -> Option<domain::output_contract_repair::ProviderPlanEvidence> {
    use std::io::Read;
    #[cfg(unix)]
    use std::os::unix::fs::MetadataExt;

    const PER_FILE_CAP: usize = 262_144; // 256 KiB
    const TOTAL_CAP: usize = 1_048_576; // 1 MiB

    let source_dir = match provider_family {
        "junie" => std::path::Path::new(workspace_root)
            .join(".junie")
            .join("plans"),
        _ => return None,
    };

    // Canonicalize source_dir so containment checks are stable.
    let canonical_source_dir = match source_dir.canonicalize() {
        Ok(c) => c,
        Err(_) => return None,
    };

    // SEC-P079-HIGH-001: verify that the canonical source directory is still within the
    // workspace root. If .junie or plans is a symlink pointing outside the workspace,
    // canonicalize() would have resolved it and the resulting path would escape the
    // workspace boundary. Component-aware starts_with catches that.
    let canonical_workspace_root = match std::path::Path::new(workspace_root).canonicalize() {
        Ok(c) => c,
        Err(_) => return None,
    };
    if !canonical_source_dir.starts_with(&canonical_workspace_root) {
        warn!(
            "P079 plan evidence: canonical source dir {} escapes workspace root {}; \
             skipping (symlinked .junie or plans directory?)",
            canonical_source_dir.display(),
            canonical_workspace_root.display()
        );
        return None;
    }

    // SEC-P079-001: open the plans directory as a dirfd with O_NOFOLLOW to eliminate
    // TOCTOU between path canonicalization and per-file opens. If .junie/plans is itself
    // a symlink this open will fail (ELOOP/ENOTDIR). Subsequent file opens use
    // openat(plans_dirfd, filename) so they are pinned to this directory inode.
    #[cfg(unix)]
    let plans_dirfd: std::os::unix::io::OwnedFd = {
        use std::ffi::CString;
        use std::os::unix::ffi::OsStrExt;
        use std::os::unix::io::FromRawFd;
        let path_cstr = match CString::new(canonical_source_dir.as_os_str().as_bytes()) {
            Ok(c) => c,
            Err(_) => return None,
        };
        let fd = unsafe {
            libc::open(
                path_cstr.as_ptr(),
                libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            )
        };
        if fd < 0 {
            return None;
        }
        unsafe { std::os::unix::io::OwnedFd::from_raw_fd(fd) }
    };

    let entries = match std::fs::read_dir(&canonical_source_dir) {
        Ok(e) => e,
        Err(_) => return None,
    };

    let mut collected_paths: Vec<String> = Vec::new();
    let mut redactions_applied: Vec<String> = Vec::new();
    let mut total_bytes: usize = 0;
    let mut truncated_at_cap = false;

    for entry in entries.flatten() {
        // SEC-P079-HIGH-001: reject symlinks — file_type() uses lstat(), not stat().
        let ft = match entry.file_type() {
            Ok(ft) => ft,
            Err(_) => continue,
        };
        if !ft.is_file() {
            continue;
        }

        // SEC-P079-HIGH-001: reject hard links (nlink > 1) — a provider can hard-link
        // a sensitive file from outside the workspace into the plan directory.
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            if let Ok(meta) = entry.metadata() {
                if meta.nlink() > 1 {
                    warn!(
                        "P079 plan evidence: skipping hard-linked entry: {:?}",
                        entry.path()
                    );
                    continue;
                }
            }
        }

        let path = entry.path();
        // Only .md files.
        if path.extension().and_then(|e| e.to_str()) != Some("md") {
            continue;
        }

        // Sanitize the filename: reject entries with null bytes, path separators, or
        // control characters that could escape the destination directory.
        let raw_name = match path.file_name() {
            Some(n) => n.to_string_lossy().into_owned(),
            None => continue,
        };
        if raw_name.is_empty()
            || raw_name.contains('\0')
            || raw_name.contains('/')
            || raw_name.contains('\\')
            || raw_name.chars().any(|c| c.is_control())
        {
            warn!(
                "P079 plan evidence: skipping entry with unsafe filename characters: {:?}",
                raw_name
            );
            continue;
        }
        // Verify containment without canonicalizing the entry: canonicalize() follows
        // symlinks. read_dir gives direct children, so require the parent to be exactly
        // the canonical source dir before opening the final component with O_NOFOLLOW.
        if path.parent() != Some(canonical_source_dir.as_path()) {
            warn!(
                "P079 plan evidence: skipping entry outside source dir: {}",
                path.display()
            );
            continue;
        }

        if total_bytes >= TOTAL_CAP {
            truncated_at_cap = true;
            break;
        }

        let remaining_cap = (TOTAL_CAP - total_bytes).min(PER_FILE_CAP);
        // SEC-P079-001: open via openat(plans_dirfd, filename) to eliminate the TOCTOU
        // window between read_dir and open. O_NOFOLLOW rejects symlinks at the file level.
        #[cfg(unix)]
        let opened: std::fs::File = {
            use std::ffi::CString;
            use std::os::unix::io::{AsRawFd, FromRawFd};
            let name_cstr = match CString::new(raw_name.as_bytes()) {
                Ok(c) => c,
                Err(_) => continue,
            };
            let file_fd = unsafe {
                libc::openat(
                    plans_dirfd.as_raw_fd(),
                    name_cstr.as_ptr(),
                    libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
                )
            };
            if file_fd < 0 {
                continue;
            }
            unsafe { std::fs::File::from_raw_fd(file_fd) }
        };
        #[cfg(not(unix))]
        let opened: std::fs::File = {
            let mut open_options = std::fs::OpenOptions::new();
            open_options.read(true);
            match open_options.open(&path) {
                Ok(file) => file,
                Err(_) => continue,
            }
        };
        let metadata = match opened.metadata() {
            Ok(metadata) => metadata,
            Err(_) => continue,
        };
        if !metadata.is_file() {
            continue;
        }
        #[cfg(unix)]
        if metadata.nlink() > 1 {
            warn!(
                "P079 plan evidence: skipping hard-linked entry: {}",
                path.display()
            );
            continue;
        }

        let mut raw =
            Vec::with_capacity(remaining_cap.min(metadata.len() as usize).saturating_add(1));
        if opened
            .take(remaining_cap.saturating_add(1) as u64)
            .read_to_end(&mut raw)
            .is_err()
        {
            continue;
        }
        let content_len = raw.len().min(remaining_cap);
        if raw.len() > remaining_cap {
            truncated_at_cap = true;
        }
        let content_bytes = &raw[..content_len];
        let content_str = String::from_utf8_lossy(content_bytes).into_owned();
        let (redacted, file_redactions) =
            p079_redact_plan_evidence_content(&content_str, workspace_root, meta_root_abs);

        if !file_redactions.is_empty() {
            for r in &file_redactions {
                if !redactions_applied.contains(r) {
                    redactions_applied.push(r.clone());
                }
            }
        }

        let file_name = raw_name;
        let dest_path = plan_ev_dir.join(&file_name);
        // Use write_discovered_output so the destination write goes through the O_NOFOLLOW
        // dirfd walk (SEC-001). This prevents a symlinked dest component from redirecting
        // the write outside the P079-owned directory, and creates the file with mode 0600.
        if let Err(e) = write_discovered_output(
            dest_path.to_str().unwrap_or_default(),
            redacted.as_bytes(),
            Some(&plan_ev_dir),
        ) {
            warn!(
                "P079 plan evidence: failed to write {}: {}",
                dest_path.display(),
                e
            );
            continue;
        }

        // Build meta-root-relative path using agent_execution_id per P079 approved contract.
        // Truncation is tracked via truncated_at_cap bool;
        // do NOT append " [truncated]" to the path string — it breaks Copy Path/Reveal workflows.
        let relative =
            format!("output_contract_repair/{agent_execution_id}/plan_evidence/{file_name}");
        collected_paths.push(relative);
        total_bytes += content_bytes.len();
    }

    if collected_paths.is_empty() {
        return None;
    }

    Some(domain::output_contract_repair::ProviderPlanEvidence {
        paths: collected_paths,
        redactions_applied,
        truncated_at_cap,
        accepted_as_output: false,
    })
}

/// ASCII-only case-insensitive substring search. Returns the byte offset of `needle` in
/// `haystack`, or `None` if not found. Safe for use with arbitrary UTF-8 `haystack` because
/// all `needle` bytes must be ASCII (0x00–0x7F), which can never appear as continuation bytes
/// in multi-byte UTF-8 sequences. The returned offset is a valid UTF-8 boundary in `haystack`.
fn ascii_ci_find(haystack: &str, needle: &str) -> Option<usize> {
    let hb = haystack.as_bytes();
    let nb = needle.as_bytes();
    if nb.is_empty() {
        return Some(0);
    }
    if hb.len() < nb.len() {
        return None;
    }
    'outer: for i in 0..=hb.len().saturating_sub(nb.len()) {
        for (j, &n) in nb.iter().enumerate() {
            if hb[i + j].to_ascii_lowercase() != n {
                continue 'outer;
            }
        }
        return Some(i);
    }
    None
}

/// Apply P079 SEC-003 redaction to plan-evidence file content.
/// Strips credentials, tokens, and absolute paths outside workspace/meta-root.
/// Uses token-level string scanning without regex.
fn p079_redact_plan_evidence_content(
    content: &str,
    _workspace_root: &str,
    meta_root_abs: &std::path::Path,
) -> (String, Vec<String>) {
    let meta_root_str = meta_root_abs.to_string_lossy();
    let mut out = String::with_capacity(content.len());
    let mut redactions: Vec<String> = Vec::new();
    let mut in_private_key_block = false;

    // Process line-by-line for targeted credential and path redaction.
    let mut in_pem_block = false;
    for line in content.lines() {
        let mut redacted_line = line.to_string();
        let lower_original_line = line.to_lowercase();

        if in_private_key_block {
            if lower_original_line.contains("-----end ")
                && lower_original_line.contains("private key-----")
            {
                in_private_key_block = false;
            }
            out.push_str("[redacted:credential]");
            out.push('\n');
            redactions.push("[redacted:credential]".to_string());
            continue;
        }
        if lower_original_line.contains("-----begin ")
            && lower_original_line.contains("private key-----")
        {
            in_private_key_block = true;
            out.push_str("[redacted:credential]");
            out.push('\n');
            redactions.push("[redacted:credential]".to_string());
            continue;
        }

        // SEC-P079-MED-002: Redact all CHAINWORKS_MCP_TOKEN=<value> patterns (case-insensitive).
        // Offset-scan to handle repeated occurrences on the same line.
        {
            const TOKEN_KEY: &str = "chainworks_mcp_token";
            const TOKEN_REPLACEMENT: &str = "CHAINWORKS_MCP_TOKEN=[redacted:credential]";
            let mut scan_offset = 0;
            loop {
                let Some(rel_idx) = ascii_ci_find(&redacted_line[scan_offset..], TOKEN_KEY) else {
                    break;
                };
                let abs_idx = scan_offset + rel_idx;
                let key_text = &redacted_line[abs_idx..abs_idx + TOKEN_KEY.len()];
                let after = &redacted_line[abs_idx + TOKEN_KEY.len()..];
                let after_trimmed = after.trim_start_matches(|c: char| c == ' ' || c == '=');
                let sep_len = after.len() - after_trimmed.len();
                if sep_len > 0 && !after_trimmed.starts_with("[redacted:") {
                    let val_end = after_trimmed
                        .find(|c: char| c.is_whitespace())
                        .unwrap_or(after_trimmed.len());
                    if val_end > 0 {
                        let full_suffix = &after[..sep_len + val_end];
                        redacted_line = redacted_line.replacen(
                            &format!("{key_text}{full_suffix}"),
                            TOKEN_REPLACEMENT,
                            1,
                        );
                        redactions.push("[redacted:credential]".to_string());
                        scan_offset = abs_idx + TOKEN_REPLACEMENT.len();
                        continue;
                    }
                }
                scan_offset = abs_idx + TOKEN_KEY.len();
            }
        }

        // Redact "Authorization: Bearer <token>" and "Authorization=Bearer <token>" patterns
        // (case-insensitive). Accepts ':' or '=' as separator, with optional surrounding
        // whitespace (P079-SEC-HIGH-001: Authorization=Bearer form was previously missed).
        // Offset-scan handles repeated occurrences on the same line.
        {
            const AUTH_KEY_BASE: &str = "authorization";
            const BEARER_REPLACEMENT: &str = "Bearer [redacted:credential]";
            let mut scan_offset = 0;
            loop {
                let Some(rel_idx) = ascii_ci_find(&redacted_line[scan_offset..], AUTH_KEY_BASE)
                else {
                    break;
                };
                let abs_idx = scan_offset + rel_idx;
                let after_key = &redacted_line[abs_idx + AUTH_KEY_BASE.len()..];
                // Skip optional whitespace before the separator.
                let ws_before = after_key.len()
                    - after_key
                        .trim_start_matches(|c: char| c == ' ' || c == '\t')
                        .len();
                let after_ws = &after_key[ws_before..];
                // Accept ':' or '=' as the separator (P079-SEC-HIGH-001).
                if !after_ws.starts_with(':') && !after_ws.starts_with('=') {
                    scan_offset = abs_idx + AUTH_KEY_BASE.len();
                    continue;
                }
                let rest = &after_key[ws_before + 1..]; // skip the separator character
                let rest_trimmed = rest.trim_start();
                // SEC-P079-HIGH-001: use ascii_ci_find so the byte offset used to index
                // rest_trimmed comes from the original string, not a to_lowercase() copy
                // whose expansion could misalign on non-ASCII input.
                if ascii_ci_find(rest_trimmed, "bearer").map_or(false, |pos| pos == 0) {
                    let after_keyword = &rest_trimmed["bearer".len()..];
                    let after_bearer = after_keyword.trim_start();
                    let bearer_start = rest.len() - rest_trimmed.len();
                    let separator_len = after_keyword.len() - after_bearer.len();
                    if !after_bearer.starts_with("[redacted:") {
                        let val_end = after_bearer
                            .find(|c: char| c.is_whitespace())
                            .unwrap_or(after_bearer.len());
                        if val_end > 0 {
                            let original_bearer_region = &rest[bearer_start
                                ..bearer_start + "bearer".len() + separator_len + val_end];
                            redacted_line = redacted_line.replacen(
                                original_bearer_region,
                                BEARER_REPLACEMENT,
                                1,
                            );
                            redactions.push("[redacted:credential]".to_string());
                            scan_offset = abs_idx
                                + AUTH_KEY_BASE.len()
                                + ws_before
                                + 1
                                + bearer_start
                                + BEARER_REPLACEMENT.len();
                            continue;
                        }
                    }
                }
                scan_offset = abs_idx + AUTH_KEY_BASE.len();
            }
        }

        // SEC-P079-MED-001: Redact "Authorization: Basic <credentials>" patterns.
        // Covers HTTP Basic auth headers where credentials are base64-encoded user:pass.
        // Same offset-scan structure as the Bearer block above.
        {
            const BASIC_REPLACEMENT: &str = "Basic [redacted:credential]";
            let mut scan_offset = 0;
            loop {
                let Some(rel_idx) = ascii_ci_find(&redacted_line[scan_offset..], "authorization")
                else {
                    break;
                };
                let abs_idx = scan_offset + rel_idx;
                let after_key = &redacted_line[abs_idx + "authorization".len()..];
                let ws_before = after_key.len()
                    - after_key
                        .trim_start_matches(|c: char| c == ' ' || c == '\t')
                        .len();
                let after_ws = &after_key[ws_before..];
                if !after_ws.starts_with(':') && !after_ws.starts_with('=') {
                    scan_offset = abs_idx + "authorization".len();
                    continue;
                }
                let rest = &after_key[ws_before + 1..];
                let rest_trimmed = rest.trim_start();
                if ascii_ci_find(rest_trimmed, "basic").map_or(false, |pos| pos == 0) {
                    let after_keyword = &rest_trimmed["basic".len()..];
                    let after_basic = after_keyword.trim_start();
                    let basic_start = rest.len() - rest_trimmed.len();
                    let separator_len = after_keyword.len() - after_basic.len();
                    if !after_basic.starts_with("[redacted:") {
                        let val_end = after_basic
                            .find(|c: char| c.is_whitespace())
                            .unwrap_or(after_basic.len());
                        if val_end > 0 {
                            let original_basic_region = &rest[basic_start
                                ..basic_start + "basic".len() + separator_len + val_end];
                            redacted_line =
                                redacted_line.replacen(original_basic_region, BASIC_REPLACEMENT, 1);
                            redactions.push("[redacted:credential]".to_string());
                            scan_offset = abs_idx
                                + "authorization".len()
                                + ws_before
                                + 1
                                + basic_start
                                + BASIC_REPLACEMENT.len();
                            continue;
                        }
                    }
                }
                scan_offset = abs_idx + "authorization".len();
            }
        }

        // SEC-P079-MED-002: Redact PEM private key blocks (multi-line).
        if redacted_line.contains("-----BEGIN") {
            in_pem_block = true;
        }
        if in_pem_block {
            redacted_line = "[redacted:private_key_block]".to_string();
            redactions.push("[redacted:private_key_block]".to_string());
            if line.contains("-----END") {
                in_pem_block = false;
            }
            out.push_str(&redacted_line);
            out.push('\n');
            continue;
        }

        // SEC-P079-MED-002 / SEC-P079-001: Redact generic key-value credential assignments.
        // Covers bare forms (token:, api_key=, ...) and quoted JSON forms ("api_key": "value").
        // The quoted-JSON check is done first so it handles Codex auth.json-shaped fragments
        // before the bare-key pass, preventing partial matches that could leave secrets intact.
        {
            // SEC-P079-001: quoted JSON credential keys — {"api_key":"value"}, {"OPENAI_API_KEY":"value"}, etc.
            // Recompute lowercase from the current (possibly modified) redacted_line for each key
            // so byte offsets remain aligned even if a prior key's value was replaced.
            // All needles must be lowercase — ascii_ci_find lowercases the haystack but NOT the
            // needle, so "clientSecret" would never match; use "clientsecret" instead.
            const JSON_CRED_KEYS: &[&str] = &[
                "openai_api_key",
                "api_key",
                "access_token",
                "refresh_token",
                "id_token",
                "password",
                "secret",
                "private_key",
                "auth_token",
                "token",
                "apikey",
                "access_key",
                // SEC-P079-MED-001: aliases missed in original pass.
                "client_secret",
                "clientsecret", // matches camelCase clientSecret
                "accesstoken",  // matches camelCase accessToken
                "refreshtoken", // matches camelCase refreshToken
                "aws_secret_access_key",
            ];
            for key in JSON_CRED_KEYS {
                // Offset-scan to redact ALL occurrences of this JSON credential key on the line.
                const JSON_VAL_REPLACEMENT: &str = "\"[redacted:credential]\"";
                let mut scan_offset = 0;
                loop {
                    let quoted_key = format!("\"{}\"", key);
                    let Some(rel_pos) =
                        ascii_ci_find(&redacted_line[scan_offset..], quoted_key.as_str())
                    else {
                        break;
                    };
                    let abs_key_pos = scan_offset + rel_pos;
                    let after_key = &redacted_line[abs_key_pos + quoted_key.len()..];
                    let after_key_trimmed =
                        after_key.trim_start_matches(|c: char| c == ' ' || c == ':' || c == '\t');
                    // Only redact if value is a non-redacted quoted string (JSON string value shape).
                    if after_key_trimmed.starts_with('"')
                        && !after_key_trimmed.starts_with("\"[redacted:")
                    {
                        let prefix_len = after_key.len() - after_key_trimmed.len();
                        let val_body = &after_key_trimmed[1..]; // skip opening "
                                                                // Find the first unescaped closing quote.
                        let val_end = {
                            let mut end = None;
                            let mut escaped = false;
                            for (i, c) in val_body.char_indices() {
                                if escaped {
                                    escaped = false;
                                    continue;
                                }
                                if c == '\\' {
                                    escaped = true;
                                    continue;
                                }
                                if c == '"' {
                                    end = Some(i);
                                    break;
                                }
                            }
                            end
                        };
                        if let Some(val_end) = val_end {
                            if val_end > 0 {
                                // Range-based replacement anchored to the matched credential field
                                // position (SEC-P079-001). replacen(&fragment, …, 1) would match
                                // the first occurrence of the value anywhere in the line, leaving
                                // the actual credential intact when a benign field carries the
                                // same value earlier on the same line.
                                let val_start = abs_key_pos + quoted_key.len() + prefix_len;
                                let val_total_len = val_end + 2; // opening " + body bytes + closing "
                                redacted_line = format!(
                                    "{}{}{}",
                                    &redacted_line[..val_start],
                                    JSON_VAL_REPLACEMENT,
                                    &redacted_line[val_start + val_total_len..]
                                );
                                redactions.push("[redacted:credential]".to_string());
                                scan_offset = val_start + JSON_VAL_REPLACEMENT.len();
                                continue;
                            }
                        }
                    }
                    scan_offset = abs_key_pos + quoted_key.len();
                }
            }
        }
        {
            // P079-SEC-HIGH-001: match bare key names then optional whitespace + ':' or '='
            // so forms like "password = value" and "api_key : value" are caught in addition
            // to the compact forms "password:value" and "api_key=value".
            // All needles must be lowercase (ascii_ci_find lowercases haystack, not needle).
            const KV_KEY_NAMES: &[&str] = &[
                "password",
                "secret",
                "token",
                "api_key",
                "apikey",
                "access_key",
                "private_key",
                "auth_token",
                // SEC-P079-MED-001: aliases missed in original pass.
                "client_secret",
                "aws_secret_access_key",
            ];
            const KV_REPLACEMENT: &str = "[redacted:credential]";
            // kv_skip: key-start positions of short/false-positive matches to skip in future
            // iterations instead of halting the entire scan (SEC-P079-002).
            let mut kv_skip: Vec<usize> = Vec::new();
            loop {
                // Find the leftmost non-redacted KV occurrence across all key names.
                // best = (key_start, val_text_start) so value replacement is range-based.
                // ascii_ci_find returns offsets into the original string, avoiding the
                // byte-offset misalignment that to_lowercase() can introduce for non-ASCII input.
                let mut best: Option<(usize, usize)> = None;
                for key_name in KV_KEY_NAMES {
                    let mut search_at = 0;
                    while search_at < redacted_line.len() {
                        let Some(rel_idx) = ascii_ci_find(&redacted_line[search_at..], key_name)
                        else {
                            break;
                        };
                        let abs_idx = search_at + rel_idx;
                        if kv_skip.contains(&abs_idx) {
                            search_at = abs_idx + key_name.len();
                            continue;
                        }
                        // Optional whitespace then ':' or '='
                        let after_name = &redacted_line[abs_idx + key_name.len()..];
                        let ws_len = after_name.len()
                            - after_name
                                .trim_start_matches(|c: char| c == ' ' || c == '\t')
                                .len();
                        let after_ws = &after_name[ws_len..];
                        if after_ws.starts_with(':') || after_ws.starts_with('=') {
                            let sep_end = abs_idx + key_name.len() + ws_len + 1;
                            let val_part = &redacted_line[sep_end..];
                            let val_trimmed = val_part.trim_start_matches(|c: char| {
                                c == ' ' || c == '\t' || c == '"' || c == '\''
                            });
                            if !val_trimmed.starts_with("[redacted:") {
                                let val_text_start = sep_end + (val_part.len() - val_trimmed.len());
                                if best.map_or(true, |(b, _)| abs_idx < b) {
                                    best = Some((abs_idx, val_text_start));
                                }
                                break; // leftmost found for this key_name; check other keys
                            }
                        }
                        search_at = abs_idx + key_name.len();
                    }
                }
                let Some((key_start, val_text_start)) = best else {
                    break;
                };
                let after = &redacted_line[val_text_start..];
                let val_end = after
                    .find(|c: char| matches!(c, ' ' | '\t' | '"' | '\'' | ',' | '}' | ']'))
                    .unwrap_or(after.len());
                if val_end >= 4 {
                    // Range-based replacement anchored to the matched value position to avoid
                    // clobbering the same value appearing earlier in the line for a different field.
                    redacted_line = format!(
                        "{}{}{}",
                        &redacted_line[..val_text_start],
                        KV_REPLACEMENT,
                        &redacted_line[val_text_start + val_end..]
                    );
                    redactions.push("[redacted:credential]".to_string());
                } else {
                    kv_skip.push(key_start);
                }
            }
        }

        // SEC-P079-MED-002: Redact well-known API key prefixes (8+ chars following prefix).
        // Expanded set: original + GitHub, AWS, Slack token shapes.
        for prefix in &[
            "sk-ant-",
            "sk-",
            "AIza",
            "anth-",
            "ghp_",
            "ghs_",
            "gho_",
            "github_pat_",
            "AKIA",
            "ASIA",
            "xoxb-",
            "xoxp-",
            "xoxa-",
            "xoxr-",
        ] {
            // Offset-based scan: advance past short non-credential prefix matches instead of
            // halting the entire loop so later real credentials on the same line are found
            // (SEC-P079-002).
            let mut scan_from: usize = 0;
            loop {
                let Some(rel_idx) = redacted_line[scan_from..].find(prefix) else {
                    break;
                };
                let idx = scan_from + rel_idx;
                let after = &redacted_line[idx + prefix.len()..];
                let key_end = after
                    .find(|c: char| !c.is_alphanumeric() && c != '_' && c != '-')
                    .unwrap_or(after.len());
                if key_end >= 8 {
                    let full_key = &redacted_line[idx..idx + prefix.len() + key_end];
                    redacted_line = redacted_line.replacen(full_key, "[redacted:credential]", 1);
                    redactions.push("[redacted:credential]".to_string());
                    scan_from = 0;
                } else {
                    scan_from = idx + prefix.len() + key_end.max(1);
                }
            }
        }

        // Redact absolute paths that don't resolve under workspace_root or meta_root.
        // Scan for token-boundary '/' followed by at least 2 path components.
        // P079-SEC-HIGH-001: expanded boundary set catches path=/Users/..., backtick-wrapped
        // paths, parenthesized/bracketed/brace-enclosed paths, and comma-separated lists.
        let mut path_result = String::with_capacity(redacted_line.len());
        let bytes = redacted_line.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            if bytes[i] == b'/'
                && (i == 0
                    || bytes[i - 1] == b' '
                    || bytes[i - 1] == b'\t'
                    || bytes[i - 1] == b'"'
                    || bytes[i - 1] == b'\''
                    || bytes[i - 1] == b'='
                    || bytes[i - 1] == b':'
                    || bytes[i - 1] == b'`'
                    || bytes[i - 1] == b'('
                    || bytes[i - 1] == b'['
                    || bytes[i - 1] == b'{'
                    || bytes[i - 1] == b'<'
                    || bytes[i - 1] == b',')
            {
                // Scan for the full path token.
                let start = i;
                let mut j = i + 1;
                while j < bytes.len()
                    && (bytes[j] == b'/'
                        || bytes[j].is_ascii_alphanumeric()
                        || bytes[j] == b'_'
                        || bytes[j] == b'-'
                        || bytes[j] == b'.'
                        || bytes[j] == b' ')
                {
                    j += 1;
                    // Stop at spaces unless they look like path continuation.
                    if j < bytes.len()
                        && bytes[j - 1] == b' '
                        && (j >= bytes.len() || bytes[j] != b'/')
                    {
                        j -= 1;
                        break;
                    }
                }
                let candidate = &redacted_line[start..j];
                let component_count = candidate.matches('/').count();
                if component_count >= 2 {
                    // Absolute path with 2+ segments.
                    // SEC-P079-003: only preserve paths inside meta_root. Workspace paths can
                    // contain usernames and workspace layout that must not leak through evidence
                    // readback (e.g. /Users/alice/project/src/main.rs discloses the local user).
                    // meta_root containment uses component-aware checks to prevent sibling-prefix
                    // (/workspace-secret) and ../ escape leaks.
                    if !p079_path_inside_root(candidate, meta_root_str.as_ref()) {
                        path_result.push_str("[redacted:abs_path]");
                        redactions.push("[redacted:abs_path]".to_string());
                        i = j;
                        continue;
                    }
                }
                path_result.push_str(&redacted_line[start..j]);
                i = j;
            } else {
                path_result.push(redacted_line.as_bytes()[i] as char);
                i += 1;
            }
        }
        redacted_line = path_result;

        out.push_str(&redacted_line);
        out.push('\n');
    }

    (out, redactions)
}

/// SEC-P079-003: redact and cap transport error strings before they are persisted as
/// session event details. ACP/provider error strings can contain prompt fragments,
/// local paths, or credential-like text; this function removes the most dangerous
/// patterns and truncates to a safe length so readback paths don't surface raw errors.
fn p079_redact_transport_error(raw: &str) -> String {
    const MAX_ERROR_BYTES: usize = 256;
    // Truncate at a UTF-8 boundary.
    let truncated = if raw.len() > MAX_ERROR_BYTES {
        let mut end = MAX_ERROR_BYTES;
        while !raw.is_char_boundary(end) {
            end -= 1;
        }
        &raw[..end]
    } else {
        raw
    };
    // Redact absolute path-looking substrings. Covers common Unix/macOS roots including
    // /private (macOS canonical prefix), /tmp, /Volumes, /root (Linux root home), /proc,
    // /sys, /run in addition to the user-data roots /Users, /home, /var, /etc.
    let stage1 = redact_pattern(
        truncated,
        |s| {
            s.contains("/Users/")
                || s.contains("/home/")
                || s.contains("/var/")
                || s.contains("/etc/")
                || s.contains("/private/")
                || s.contains("/tmp/")
                || s.contains("/Volumes/")
                || s.contains("/root/")
                || s.contains("/proc/")
                || s.contains("/sys/")
                || s.contains("/run/")
        },
        "[PATH_REDACTED]",
    );
    // Redact bearer / credential patterns including common API token prefixes.
    let stage2 = redact_pattern(
        &stage1,
        |s| {
            let l = s.to_lowercase();
            l.contains("bearer ")
                || l.contains("password")
                || l.contains("api_key")
                || l.contains("secret")
                || s.contains("sk-ant-")
                || s.contains("sk-")
                || s.contains("ghp_")
                || s.contains("ghs_")
                || s.contains("gho_")
                || s.contains("github_pat_")
                || s.contains("AKIA")
                || s.contains("ASIA")
                || s.contains("xoxb-")
                || s.contains("xoxp-")
                || s.contains("anth-")
        },
        "[CREDENTIAL_REDACTED]",
    );
    stage2
}

/// Replace the entire string with `replacement` if `predicate` matches.
/// Used by `p079_redact_transport_error` for a conservative token-level redaction.
fn redact_pattern(s: &str, predicate: impl Fn(&str) -> bool, replacement: &str) -> String {
    if predicate(s) {
        replacement.to_string()
    } else {
        s.to_string()
    }
}

/// before dispatching a same-session repair turn. Establishes the correct ordered
/// recovery lane: transcript recovery → same-session repair → provider fallback.
///
/// Bounded scan: default 262144 bytes max (SEC-002 fail-closed for oversized transcripts),
/// configurable via CHAINWORKS_P079_TRANSCRIPT_RECOVERY_MAX_BYTES (1 KiB..1 MiB).
/// depth 32, 64 chunks examined. Transport-derived attribution is NOT yet implemented
/// in this pass; until it is, the function conservatively returns `Unavailable` with
/// subtype `attribution_not_verified` so same-session repair is always attempted.
/// The evidence record is still written with correct bounds metadata.
fn p079_read_transcript_recovery_max_bytes() -> usize {
    const DEFAULT: usize = 262_144; // 256 KiB
    const MIN: usize = 1_024; // 1 KiB
    const MAX: usize = 1_048_576; // 1 MiB
    std::env::var("CHAINWORKS_P079_TRANSCRIPT_RECOVERY_MAX_BYTES")
        .ok()
        .and_then(|v| v.parse::<usize>().ok())
        .map(|v| v.clamp(MIN, MAX))
        .unwrap_or(DEFAULT)
}

#[derive(Clone)]
struct P079TranscriptRecoveryAttempt {
    evidence: domain::output_contract_repair::TranscriptRecovery,
    settlement: Option<DeclaredOutputDiscoverySettlement>,
}

#[cfg(test)]
fn p079_attempt_transcript_recovery(
    transcript_text: Option<&str>,
    expected_outputs: &[ExpectedOutputSpec],
    pre_prompt_expected_outputs: &[PrePromptExpectedOutputMetadata],
) -> P079TranscriptRecoveryAttempt {
    p079_attempt_transcript_recovery_with_generated_run_state(
        transcript_text,
        expected_outputs,
        pre_prompt_expected_outputs,
        None,
    )
}

fn p079_attempt_transcript_recovery_with_generated_run_state(
    transcript_text: Option<&str>,
    expected_outputs: &[ExpectedOutputSpec],
    pre_prompt_expected_outputs: &[PrePromptExpectedOutputMetadata],
    generated_run_state: Option<&GeneratedRunStateOutput>,
) -> P079TranscriptRecoveryAttempt {
    let max_bytes = p079_read_transcript_recovery_max_bytes();
    const MAX_DEPTH: u32 = 32;
    const MAX_CHUNKS: u32 = 64;

    let base = domain::output_contract_repair::TranscriptRecovery {
        result: domain::output_contract_repair::TranscriptRecoveryResult::Unavailable,
        result_subtype: None,
        recovery_source: None,
        bytes_examined: Some(0),
        max_recovery_payload_bytes: max_bytes as u64,
        max_json_depth: MAX_DEPTH,
        max_chunks_examined: MAX_CHUNKS,
        recovery_parser_version: "p079_recovery_v1".to_string(),
    };

    // No transcript available — Unavailable with no subtype (no_transcript is not an approved enum value).
    let transcript = match transcript_text {
        None | Some("") => {
            return P079TranscriptRecoveryAttempt {
                evidence: base,
                settlement: None,
            };
        }
        Some(t) => t,
    };

    let bytes_examined = transcript.len().min(max_bytes) as u64;

    // SEC-002: fail-closed for oversized transcripts. Do not attempt partial scans.
    if transcript.len() > max_bytes {
        return P079TranscriptRecoveryAttempt {
            evidence: domain::output_contract_repair::TranscriptRecovery {
                result_subtype: Some("oversized_payload".to_string()),
                bytes_examined: Some(bytes_examined),
                ..base
            },
            settlement: None,
        };
    }

    // No declared outputs to recover — not needed.
    if expected_outputs.is_empty() {
        return P079TranscriptRecoveryAttempt {
            evidence: domain::output_contract_repair::TranscriptRecovery {
                result: domain::output_contract_repair::TranscriptRecoveryResult::NotNeeded,
                bytes_examined: Some(bytes_examined),
                ..base
            },
            settlement: None,
        };
    }

    let artifacts = acp::transport::extract_output_envelopes(transcript, expected_outputs);
    if artifacts.is_empty() {
        return P079TranscriptRecoveryAttempt {
            evidence: domain::output_contract_repair::TranscriptRecovery {
                result_subtype: Some("unattributable_envelope".to_string()),
                bytes_examined: Some(bytes_examined),
                ..base
            },
            settlement: None,
        };
    }

    let transport_attributed = artifacts.iter().all(|artifact| {
        artifact.source_kind == acp::DiscoveredArtifactSourceKind::ProviderEnvelope
    });
    if !transport_attributed {
        // Raw JSON `CHAINWORKS_OUTPUT` in transcript text is not enough proof that
        // the provider owned the payload. Only transport-owned provider envelope
        // markers are accepted for P079 recovery.
        return P079TranscriptRecoveryAttempt {
            evidence: domain::output_contract_repair::TranscriptRecovery {
                result_subtype: Some("attribution_not_verified".to_string()),
                bytes_examined: Some(bytes_examined),
                ..base
            },
            settlement: None,
        };
    }

    P079TranscriptRecoveryAttempt {
        evidence: domain::output_contract_repair::TranscriptRecovery {
            result: domain::output_contract_repair::TranscriptRecoveryResult::Accepted,
            recovery_source: Some(domain::output_contract_repair::RecoverySource::Transcript),
            bytes_examined: Some(bytes_examined),
            ..base
        },
        settlement: Some(
            build_declared_output_discovery_settlement_with_generated_run_state(
                expected_outputs,
                &artifacts,
                pre_prompt_expected_outputs,
                &StdDiscoveryFilesystem,
                generated_run_state,
            ),
        ),
    }
}

fn output_contract_repair_prompt(
    validation: &TaskValidationSummary,
    declared_outputs: &[DeclaredOutput],
    run_id: &str,
    stage_execution_id: &str,
    agent_execution_id: &str,
) -> String {
    const PER_FRAGMENT_CAP: usize = 2048;
    const AGGREGATE_CAP: usize = 8192;

    let mut prompt = String::new();
    prompt.push_str("### Output Contract Repair (p079_repair_v1)\n");
    // Runtime identifiers: required by approved P079 proposal for traceability in repair turns.
    prompt.push_str(&format!(
        "run_id={run_id} stage_execution_id={stage_execution_id} agent_execution_id={agent_execution_id}\n"
    ));
    prompt.push_str(
        "The previous response did not satisfy the required output contract. Use the context from \
         the immediately preceding turn and do only the minimal synthesis needed to populate these \
         outputs. Do not redo unrelated implementation work. Return only corrected \
         `CHAINWORKS_OUTPUT` payloads for the outputs listed below. Do not include Markdown, \
         explanations, or extra text. Do not wrap the JSON in code fences. Tool stdout is not an \
         output channel. Only the final assistant message is settled. Do not call shell `echo` \
         or `printf` to return `CHAINWORKS_OUTPUT`. For large canonical files that already exist \
         on disk, return a direct-file manifest instead of embedding the full content.\n",
    );
    let mut reflected_bytes: usize = 0;
    if let Some(summary) = validation.failure_summary.as_deref() {
        if reflected_bytes < AGGREGATE_CAP {
            // Fix: pass the remaining headroom as the cap to prevent a final fragment
            // from pushing reflected_bytes past AGGREGATE_CAP (off-by-one in the prior check).
            let headroom = AGGREGATE_CAP - reflected_bytes;
            let fenced = p079_sanitize_reflected_fragment(summary, PER_FRAGMENT_CAP.min(headroom));
            prompt.push_str(&format!("- Validation failure: {fenced}\n"));
            reflected_bytes += fenced.len();
        }
    }
    for result in &validation.output_results {
        if result.status == domain::validation::ValidationStatus::Passed {
            continue;
        }
        prompt.push_str(&format!("- `{}` failed", result.output_name));
        if let Some(contract_id) = result.contract_id.as_deref() {
            prompt.push_str(&format!(" contract `{contract_id}`"));
        }
        if !result.missing_fields.is_empty() {
            // Missing field names come from schema, not untrusted provider output.
            prompt.push_str(&format!(
                "; missing fields: {}",
                result.missing_fields.join(", ")
            ));
        }
        if let Some(error) = result.validation_error.as_deref() {
            if reflected_bytes < AGGREGATE_CAP {
                // Fix: pass remaining headroom to prevent overshoot past AGGREGATE_CAP.
                let headroom = AGGREGATE_CAP - reflected_bytes;
                let fenced =
                    p079_sanitize_reflected_fragment(error, PER_FRAGMENT_CAP.min(headroom));
                prompt.push_str(&format!("; error: {fenced}"));
                reflected_bytes += fenced.len();
            }
        }
        prompt.push('\n');
    }
    prompt.push_str(
        "\nReturn exactly one final JSON object. Use canonical target paths as \
         `CHAINWORKS_OUTPUT` keys; output-name keys are accepted only as fallback:\n",
    );
    let failed_outputs: Vec<DeclaredOutput> = declared_outputs
        .iter()
        .filter(|output| {
            validation.output_results.iter().any(|result| {
                result.output_name == output.output_name
                    && result.status != domain::validation::ValidationStatus::Passed
            })
        })
        .cloned()
        .collect();
    let outputs_for_example = if failed_outputs.is_empty() {
        declared_outputs.to_vec()
    } else {
        failed_outputs
    };
    for output in &outputs_for_example {
        append_status_allowed_values_for_declared_output(&mut prompt, output);
    }
    let example_outputs = chainworks_output_contract_example(&outputs_for_example);
    let example = serde_json::json!({ "CHAINWORKS_OUTPUT": example_outputs });
    if let Ok(example) = serde_json::to_string(&example) {
        prompt.push_str(&example);
        prompt.push('\n');
    }
    append_proposal_current_freeze_readiness_guidance(&mut prompt, &outputs_for_example);
    append_docs_noop_contract_guidance(&mut prompt, declared_outputs);
    prompt
}

fn code_writer_completion_repair_prompt(
    validation: &TaskValidationSummary,
    declared_outputs: &[DeclaredOutput],
) -> String {
    const PER_FRAGMENT_CAP: usize = 2048;
    const AGGREGATE_CAP: usize = 8192;

    let mut prompt = String::new();
    prompt.push_str("### Code Writer Completion Repair v1 (p079_repair_v1)\n");
    prompt.push_str(
        "The implementation work for the current attempt already happened, but the required \
         structured completion outputs did not settle. This is an output-publication turn only. \
         Do not edit repository files, do not redo implementation work, and do not call tools. \
         Return only one final JSON object containing `CHAINWORKS_OUTPUT` entries for the \
         missing or invalid outputs listed below.\n",
    );
    let mut reflected_bytes: usize = 0;
    if let Some(summary) = validation.failure_summary.as_deref() {
        if reflected_bytes < AGGREGATE_CAP {
            let fenced = p079_sanitize_reflected_fragment(summary, PER_FRAGMENT_CAP);
            prompt.push_str(&format!("- Completion failure: {fenced}\n"));
            reflected_bytes += fenced.len();
        }
    }
    for result in &validation.output_results {
        if result.status == domain::validation::ValidationStatus::Passed {
            continue;
        }
        prompt.push_str(&format!("- `{}` must be emitted", result.output_name));
        if let Some(contract_id) = result.contract_id.as_deref() {
            prompt.push_str(&format!(" using contract `{contract_id}`"));
        }
        if !result.missing_fields.is_empty() {
            prompt.push_str(&format!(
                "; missing fields: {}",
                result.missing_fields.join(", ")
            ));
        }
        if let Some(error) = result.validation_error.as_deref() {
            if reflected_bytes < AGGREGATE_CAP {
                let fenced = p079_sanitize_reflected_fragment(error, PER_FRAGMENT_CAP);
                // Only append if the fragment fits within the remaining budget to avoid
                // exceeding AGGREGATE_CAP by one full PER_FRAGMENT_CAP fragment.
                let remaining = AGGREGATE_CAP.saturating_sub(reflected_bytes);
                if fenced.len() <= remaining {
                    prompt.push_str(&format!("; validation error: {fenced}"));
                    reflected_bytes += fenced.len();
                }
            }
        }
        prompt.push('\n');
    }
    prompt.push_str(
        "\nReturn exactly one JSON object. Use output names as `CHAINWORKS_OUTPUT` keys. \
         Canonical target paths are accepted as fallback only. If a missing/invalid output already \
         exists as a large canonical file, do not embed the full content; return a direct-file \
         manifest instead: `{ \"mode\": \"direct_file\", \"output_name\": \"<name>\", \"path\": \
         \"<canonical path>\", \"digest\": \"sha256:<digest>\", \"size_bytes\": <bytes> }`.\n",
    );
    let failed_outputs: Vec<DeclaredOutput> = declared_outputs
        .iter()
        .filter(|output| {
            validation.output_results.iter().any(|result| {
                result.output_name == output.output_name
                    && result.status != domain::validation::ValidationStatus::Passed
            })
        })
        .cloned()
        .collect();
    let outputs_for_example = if failed_outputs.is_empty() {
        declared_outputs.to_vec()
    } else {
        failed_outputs
    };
    for output in &outputs_for_example {
        append_status_allowed_values_for_declared_output(&mut prompt, output);
    }
    let example_outputs = chainworks_output_contract_example_by_output_name(&outputs_for_example);
    let example = serde_json::json!({ "CHAINWORKS_OUTPUT": example_outputs });
    if let Ok(example) = serde_json::to_string(&example) {
        prompt.push_str(&example);
        prompt.push('\n');
    }
    append_docs_noop_contract_guidance(&mut prompt, declared_outputs);
    prompt
}

fn merge_contract_repair_result(initial: &mut acp::ExecutionResult, repair: acp::ExecutionResult) {
    initial.status = repair.status;
    initial.artifact_paths.extend(repair.artifact_paths);
    initial.discovered_artifacts = repair.discovered_artifacts;
    initial.pre_prompt_expected_outputs = repair.pre_prompt_expected_outputs;
    initial.cost_cents =
        Some(initial.cost_cents.unwrap_or_default() + repair.cost_cents.unwrap_or_default());
    initial.usage = repair.usage.or_else(|| initial.usage.clone());
    initial.provider_session_id = repair
        .provider_session_id
        .or(initial.provider_session_id.clone());
    initial.reused_existing_session = repair.reused_existing_session;
    initial.session_generation_id = repair
        .session_generation_id
        .or(initial.session_generation_id.clone());
    initial.mcp_observation = repair
        .mcp_observation
        .or_else(|| initial.mcp_observation.clone());
    if !repair.actual_mcp_extensions.is_empty() {
        initial.actual_mcp_extensions = repair.actual_mcp_extensions;
    }
    if !repair.actual_mcp_runtime_ids.is_empty() {
        initial.actual_mcp_runtime_ids = repair.actual_mcp_runtime_ids;
    }
    initial.mcp_session_startup_latency_ms = repair
        .mcp_session_startup_latency_ms
        .or(initial.mcp_session_startup_latency_ms);
    initial
        .xcode_shim_warning_events
        .extend(repair.xcode_shim_warning_events);
    initial.close_diagnostic = repair.close_diagnostic.or(initial.close_diagnostic.take());
    initial.provider_session_store_capture = repair
        .provider_session_store_capture
        .or_else(|| initial.provider_session_store_capture.clone());
    initial.acp_prompt_duration_ms = repair
        .acp_prompt_duration_ms
        .or(initial.acp_prompt_duration_ms);
    initial.acp_pre_prompt_metadata_latency_ms = repair
        .acp_pre_prompt_metadata_latency_ms
        .or(initial.acp_pre_prompt_metadata_latency_ms);
    initial.acp_pre_prompt_metadata_timeout |= repair.acp_pre_prompt_metadata_timeout;
    initial.acp_pre_prompt_metadata_digest_bytes += repair.acp_pre_prompt_metadata_digest_bytes;
    initial.legacy_broad_discovery_snapshot = repair
        .legacy_broad_discovery_snapshot
        .or_else(|| initial.legacy_broad_discovery_snapshot.clone());
    initial.transcript_text = match (initial.transcript_text.take(), repair.transcript_text) {
        (Some(initial_text), Some(repair_text)) => Some(format!(
            "{initial_text}\n\n--- output contract repair turn ---\n{repair_text}"
        )),
        (None, Some(repair_text)) => Some(repair_text),
        (Some(initial_text), None) => Some(initial_text),
        (None, None) => None,
    };
}

#[cfg(test)]
use domain::discovery::{
    ExpectedPathBaselineStatus, OutputDiscoveryProvenance, OutputReusePolicy, OutputRootClass,
    PrePromptExpectedOutputContext, SourceGenerationOwner,
};
#[cfg(all(test, unix))]
use output_discovery::write_discovered_output_dirfd_unix;
#[cfg(test)]
use output_discovery::{
    bounded_meta_root_artifact_paths_with_filesystem, build_declared_output_discovery_settlement,
    build_declared_output_discovery_settlement_with_filesystem, declared_reuse_policy_payload_ref,
    provider_envelope_payload_ref, trusted_output_root,
};
#[cfg(test)]
use std::collections::HashMap;

#[cfg(test)]
#[path = "executor/tests/p039_readback.rs"]
mod p039_readback_tests;

#[cfg(test)]
#[path = "executor/tests/direct_file_ref.rs"]
mod direct_file_ref_tests;

#[cfg(test)]
#[path = "executor/tests/run_state.rs"]
mod run_state_output_tests;

#[cfg(test)]
mod tests;
