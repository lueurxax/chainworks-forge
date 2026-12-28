use domain::error_sanitizer::sanitize_error_for_storage;
use super::*;
use super::attempt_settlement::{Patience, SettlementInterrupted};

#[derive(Debug, thiserror::Error)]
#[error("accepted_output_completion_pending")]
pub(super) struct AcceptedOutputCompletionPending;

#[derive(Debug, thiserror::Error)]
#[error("restore_requires_provider_reconciliation: {diagnostic}")]
pub(super) struct ProviderReconciliationRequired {
    diagnostic: String,
}

/// The primary access check ended without a decision, so this attempt has sent
/// nothing: no prompt, no submission and no external effect to reconcile. That
/// holds for a write-enabled task too. Never attach this once a prompt exists.
#[derive(Debug, thiserror::Error)]
#[error("input_context_review_source_check_unavailable")]
pub(super) struct UndecidedBeforeDispatch;

/// Call only for the primary dispatch. Repairs share the same check after a
/// provider has already worked and keep their reconciliation rules.
pub(super) fn before_dispatch(error: &Error) -> Option<Error> {
    error.is::<crate::review_source_check::SourceCheckUnavailable>().then(|| {
        Error::new(db::review_storage::StorageError::Unavailable).context(UndecidedBeforeDispatch)
    })
}

pub(super) fn is_new_storage_retry_error(error: &Error) -> bool {
    !acp::input_context::is_input_context_error(error)
        && !error.is::<db::repos::review_source_access::AccessError>()
        && (error.is::<db::writer::QueuedTransactionDeadline>()
            || error.downcast_ref::<db::review_storage::StorageError>()
                .is_some_and(db::review_storage::StorageError::retryable))
}

fn ordinary_read_only_payload(payload: &serde_json::Value) -> bool {
    let disabled = |name| matches!(payload.get(name), None | Some(serde_json::Value::Null | serde_json::Value::Bool(false)));
    ["worktree_write_enabled", "requires_xcode_host_execution", "xcode_broker_required", "xcode_shim_injection_signal"]
        .into_iter().all(disabled)
        && payload["owner_kind"].as_str().unwrap_or("stage_execution") == "stage_execution"
        && match payload.get("requested_mcp_server_ids") {
            None | Some(serde_json::Value::Null) => true,
            Some(serde_json::Value::Array(ids)) => ids.iter().all(|id| id.as_str().is_some_and(|id| id != "xcode")),
            _ => false,
        }
}

impl BackgroundExecutor {
    pub(super) async fn reconcile_processing_result(
        &self,
        captured: &WorkItem,
        expected: Option<domain::ids::AgentExecutionId>,
        outcome: Result<()>,
        patience: Patience,
    ) -> Result<()> {
        let outcome = self.reconcile_accepted_processing_result(&captured.id, expected, outcome, patience).await;
        let Err(original) = outcome else { return Ok(()); };
        if original.is::<AcceptedOutputCompletionPending>()
            || original.is::<SettlementInterrupted>()
            || original.is::<UndecidedBeforeDispatch>()
            || !is_new_storage_retry_error(&original)
            || captured.kind != WorkItemKind::InvokeAgent
        {
            return Err(original);
        }
        match self.answered(patience, &captured.id, "retry eligibility", || {
            self.ordinary_read_only_storage_retry(captured, expected)
        }).await {
            Ok(true) => return Err(original),
            Err(error) if error.is::<SettlementInterrupted>() => return Err(error),
            Ok(false) | Err(_) => {}
        }
        // A volatile Running hold cannot fence an unaccepted external effect
        // across startup recovery. The existing outer fail_attempt CAS makes
        // this reconciliation requirement durable, without automatic retry.
        let diagnostic = sanitize_error_for_storage(&original.to_string(), 1024);
        Err(original.context(ProviderReconciliationRequired { diagnostic }))
    }

    // The restart retry proof and live, zero-output settlement both require
    // the original running attempt and its active, unsuperseded claim. Only
    // the latter may run inside the terminal writer transaction.
    async fn active_versioned_attempt<'a>(
        connection: impl sqlx::Executor<'a, Database = sqlx::Postgres>,
        captured: &WorkItem,
        expected: domain::ids::AgentExecutionId,
    ) -> Result<Option<(String, String, Option<String>)>> {
        Ok(sqlx::query_as(
            "SELECT w.payload_json,r.workflow_snapshot_json,a.session_generation_id FROM work_items w
             JOIN runs r ON r.id=w.run_id AND r.cancellation_requested_at IS NULL
             JOIN stage_executions s ON s.id=forge.field(w.payload_json,'$.stage_execution_id')
               AND s.run_id=r.id AND s.status='running' AND s.stage_id=w.stage_id AND s.stage_id=r.current_state
             JOIN agent_executions a ON a.id=$2 AND a.stage_execution_id=s.id AND a.status='running'
               AND a.agent_id=forge.field(w.payload_json,'$.agent_id')
             JOIN artifact_source_generation_claims c ON c.run_id=r.id AND c.owner_kind='stage_execution'
               AND c.owner_id=s.id AND c.stage_execution_id=s.id AND c.agent_execution_id=a.id
               AND c.source_work_item_id=w.id AND c.claim_state='active' AND c.closed_at IS NULL
               AND c.current_session_generation_id IS NOT DISTINCT FROM a.session_generation_id
               AND c.superseding_work_item_id IS NULL AND c.superseded_at IS NULL AND c.superseded_by_agent_execution_id IS NULL
             WHERE w.id=$1 AND w.kind='invoke_agent' AND w.status='running' AND w.attempt_count=$3
               AND w.run_id=$4 AND w.stage_id IS NOT DISTINCT FROM $5 AND r.status IN ('running','waiting_approval')
               AND forge.field(w.payload_json,'$.p058_claimed.agent_execution_id')=a.id
               AND NOT EXISTS(SELECT 1 FROM host_interruption_affected_executions h WHERE h.agent_execution_id=a.id)
               AND NOT EXISTS(SELECT 1 FROM workflow_output_generations g WHERE g.run_id=r.id AND g.agent_execution_id=a.id)",
        ).bind(&captured.id).bind(expected.to_string()).bind(captured.attempt_count)
            .bind(captured.run_id.map(|id| id.to_string())).bind(captured.stage_id.as_deref())
            .fetch_optional(connection).await?)
    }

    pub(super) async fn check_empty_attempt(
        tx: &mut db::writer::QueuedTransaction,
        captured: &WorkItem,
        expected: domain::ids::AgentExecutionId,
        generation: i64,
        session_generation: Option<&str>,
    ) -> Result<()> {
        let (current, _, bound_session) = Self::active_versioned_attempt(&mut ***tx, captured, expected)
            .await?.context("empty_output_attempt_changed")?;
        // The captured bytes already incorporate the successful session CAS.
        // Only the three fields written by pin() may still differ.
        let mut pinned: serde_json::Value = serde_json::from_str(&captured.payload_json)?;
        pinned["workflow_data_plane"] = serde_json::json!("forge_api_v1");
        pinned["workflow_output_execution"] = serde_json::json!(expected);
        pinned["workflow_output_generation"] = serde_json::json!(generation);
        anyhow::ensure!(
            bound_session.as_deref() == session_generation
                && pinned["task_outputs"].as_array().is_some_and(Vec::is_empty)
                && serde_json::from_str::<serde_json::Value>(&current)? == pinned,
            "empty_output_source_changed"
        );
        Ok(())
    }

    pub(super) async fn ordinary_read_only_storage_retry(
        &self,
        captured: &WorkItem,
        expected: Option<domain::ids::AgentExecutionId>,
    ) -> Result<bool> {
        let Some(expected) = expected else { return Ok(false); };
        if claimed_agent_execution_id_from_invoke_item(captured) != Some(expected) {
            return Ok(false);
        }
        let captured_payload: serde_json::Value = serde_json::from_str(&captured.payload_json)?;
        if !ordinary_read_only_payload(&captured_payload) { return Ok(false); }
        let current = Self::active_versioned_attempt(&self.pool, captured, expected).await?;
        let Some((current,workflow,_)) = current else { return Ok(false); };
        let current: serde_json::Value = serde_json::from_str(&current)?;
        let workflow: serde_json::Value = serde_json::from_str(&workflow)?;
        if !ordinary_read_only_payload(&current)
            || workflow["workflow"]["execution"]["artifact_transport"] != "versioned_api"
            || workflow["workflow"]["execution"]["proposal_repair"] == "targeted_v1"
            || captured_payload.pointer("/p058_claimed/artifact_claim_key") != current.pointer("/p058_claimed/artifact_claim_key")
        { return Ok(false); }
        for field in ["stage_execution_id", "agent_id", "task_name", "task_inputs", "task_outputs", "declared_outputs", "owner_kind", "owner_id", "p060_input_generation", "p060_input_record", "p113_input_generation", "p113_review_context"] {
            if captured_payload.get(field) != current.get(field) { return Ok(false); }
        }
        // pin() adds these on first delivery; it preserves them on replay of
        // the same execution. Never adopt another binding during error recovery.
        for field in ["workflow_data_plane", "workflow_output_generation", "workflow_output_execution"] {
            if let Some(bound) = captured_payload.get(field) {
                if current.get(field) != Some(bound) { return Ok(false); }
            }
        }
        if current.get("workflow_output_execution").is_some_and(|bound| bound.as_str() != Some(expected.to_string().as_str()))
            || current.get("workflow_data_plane").is_some_and(|bound| bound != "forge_api_v1")
        { return Ok(false); }
        Ok(true)
    }

    pub(super) async fn reconcile_accepted_processing_result(
        &self,
        item_id: &str,
        expected: Option<domain::ids::AgentExecutionId>,
        outcome: Result<()>,
        patience: Patience,
    ) -> Result<()> {
        let Err(original) = outcome else {
            return Ok(());
        };
        // A deferred completion proved the acceptance. The terminal sweep
        // finishes it, so there is no answer left to wait for here.
        let accepted = self.answered(patience, item_id, "accepted output", || async {
            match self.work_queue.complete_accepted_output_attempt(item_id, expected).await {
                Err(error) if error.is::<work_items::AcceptedWorkflowOutputCompletionDeferred>() => {
                    Ok(Err(error))
                }
                answer => answer.map(Ok),
            }
        }).await.and_then(|answer| answer);
        match accepted {
            Ok(true) => {
                warn!(item_id, error = %sanitize_error_for_storage(&original.to_string(), 1024),
                    "Preserved accepted workflow outcome after post-commit processing failure");
                Ok(())
            }
            Ok(false) => Err(original),
            Err(error) if error.is::<work_items::AcceptedWorkflowOutputCompletionDeferred>() => {
                Err(error.context(AcceptedOutputCompletionPending))
            }
            Err(error) => Err(error),
        }
    }
}
