//! Settlement of a decision that names the exact material its author opened.
use super::*;
use db::repos::human_presentations::approvals::{self as presentation, ResolutionBasis, ResolutionRoute};
use domain::commands::ResolveApprovalCmd;
use domain::human_presentations::{contract_from_snapshot, PresentationContract, PresentationError};

/// What was verified before the writer opened.
struct Verified {
    material: db::repos::human_presentations::VerifiedMaterial,
    run: Arc<Run>,
    has_post: bool,
    p039: Option<crate::run_carry_forward::approval::ResolutionEvidence>,
}

impl CommandHandler {
    /// Carry the authenticated run scope into approval settlement without
    /// adding that permission to the journal or to replayable command data.
    pub fn handle_approval_resolution<'a>(
        &'a self,
        command: ResolveApprovalCmd,
        caller: CallerContext,
        principal: &'a auth::Principal,
    ) -> Pin<Box<dyn Future<Output = Result<Commanded>> + Send + 'a>> {
        Box::pin(async move {
            anyhow::ensure!(
                caller.principal_id == principal.id && caller.principal_class == principal.class,
                PresentationError::NotFound
            );
            auth::review_context::require_run(principal, command.run_id)
                .map_err(|_| PresentationError::NotFound)?;
            self.handle_inner(Command::ResolveApproval(command), caller, Some(principal)).await
        })
    }

    pub(super) async fn require_stage_command_contract(&self, cmd: &Command) -> Result<()> {
        let (run, stage) = match cmd {
            Command::ApproveStage(c) => (c.run_id, c.stage_id.as_str()),
            Command::RejectStage(c) => (c.run_id, c.stage_id.as_str()),
            _ => return Ok(()),
        };
        let contract = presentation::stage_contract(&self.pool, run, stage).await?;
        anyhow::ensure!(contract == PresentationContract::Legacy, PresentationError::ContextRequired);
        Ok(())
    }

    /// `None` leaves the command to the legacy settlement.
    pub(super) async fn route_presentation(
        &self,
        c: &ResolveApprovalCmd,
        caller: &CallerContext,
        journal: &CommandJournalEntry,
        approval_principal: Option<&auth::Principal>,
    ) -> Result<Option<Commanded>> {
        let approval = c.approval_id.to_string();
        let key = c.request_id.as_deref();
        match presentation::resolution_route(&self.pool, &approval, &caller.principal_id, key).await? {
            ResolutionRoute::Immutable => {
                let settled = self.resolve_presentation(c, caller, journal, approval_principal).await;
                // The denial already names the conflict. A failed refresh leaves
                // the request to the coordinator, so only record it.
                if settled.as_ref().is_err_and(|error| {
                    error.downcast_ref() == Some(&PresentationError::VersionConflict)
                }) {
                    if let Err(error) =
                        crate::human_presentations::refresh_and_notify(&self.pool, &approval, &self.events).await
                    {
                        warn!(approval_id = %approval, %error, "Changed approval material was not prepared again");
                    }
                }
                settled.map(Some)
            }
            ResolutionRoute::Legacy { key_used } => {
                anyhow::ensure!(
                    c.request_version.is_none() && c.bundle_sha256.is_none(),
                    PresentationError::ContractMismatch
                );
                anyhow::ensure!(!key_used, PresentationError::IdempotencyConflict);
                Ok(None)
            }
        }
    }

    /// Read and compile everything that must not run under the writer.
    async fn verify_resolution(
        &self,
        c: &ResolveApprovalCmd,
        pending: &presentation::PendingResolution,
    ) -> Result<Verified> {
        let material = pending.verify(&self.pool, c.run_id).await?;
        // A run whose frozen plan is lost or damaged cannot be continued. Only a
        // failed query is worth reporting as itself.
        let run = runs::find_by_id(&self.pool, c.run_id).await.map_err(|error| {
            let query_failed = error.chain().any(|cause| cause.is::<sqlx::Error>());
            if query_failed { error } else { error.context(PresentationError::Unavailable) }
        })?;
        let run = Arc::new(run.ok_or(PresentationError::Unavailable)?);
        let source = Arc::clone(&run);
        let plan = tokio::task::spawn_blocking(move || compile_run_plan_from_snapshot(&source))
            .await?
            .map_err(|_| PresentationError::Unavailable)?
            .ok_or(PresentationError::Unavailable)?;
        let state = plan
            .states
            .get(&c.stage_id)
            .filter(|state| state.is_manual_gate)
            .ok_or(PresentationError::Unavailable)?;
        let contract = contract_from_snapshot(run.workflow_snapshot_json.as_deref(), &c.stage_id)
            .map_err(|_| PresentationError::Unavailable)?;
        anyhow::ensure!(contract == PresentationContract::ImmutableV1, PresentationError::Unavailable);
        let approved = c.decision == ApprovalResolutionDecision::Approved;
        let has_post = approved && !state.post_approval_tasks.is_empty();
        // AdvanceRun selects the workflow worker from these two stored
        // pointers. The legacy flat-stage worker cannot run a configured task.
        anyhow::ensure!(
            !has_post || (run.workflow_yaml_path.is_some() && run.agent_catalog_yaml_path.is_some()),
            PresentationError::Unavailable
        );
        let p039 = crate::run_carry_forward::approval::resolution_evidence(&self.pool, c.run_id, &c.stage_id).await?;
        Ok(Verified { material, run, has_post, p039 })
    }

    async fn resolve_presentation(
        &self,
        c: &ResolveApprovalCmd,
        caller: &CallerContext,
        journal: &CommandJournalEntry,
        approval_principal: Option<&auth::Principal>,
    ) -> Result<Commanded> {
        let started = Instant::now();
        let key = c.request_id.as_deref().ok_or(PresentationError::ContextRequired)?;
        validate_caller_request_id(key)?;
        let approved = c.decision == ApprovalResolutionDecision::Approved;
        let approval_id = c.approval_id;
        let answer = |journal_id: String| Commanded {
            result: if approved {
                CommandResult::StageApproved { approval_id }
            } else {
                CommandResult::StageRejected { approval_id }
            },
            journal_id,
        };
        let permits_replay = |run| match approval_principal {
            Some(principal) => auth::review_context::require_run(principal, run).is_ok(),
            None => run == c.run_id,
        };
        // Keep the verified material across admission. A concurrent exact
        // replay can win even when this read failed in the meantime.
        let verified: Result<Option<Verified>> = async {
            let mut read = self.pool.begin().await?;
            let basis = presentation::resolution_basis_conn(&mut read, c, &caller.principal_id, permits_replay).await?;
            read.commit().await?;
            match basis {
                ResolutionBasis::Replay(_) => Ok(None),
                ResolutionBasis::Pending(pending) => self.verify_resolution(c, &pending).await.map(Some),
            }
        }
        .await;

        let mut tx = self.begin_run_command("command.ResolveApproval", journal, c.run_id).await?;
        let pending = match presentation::resolution_basis_conn(&mut tx, c, &caller.principal_id, permits_replay).await? {
            ResolutionBasis::Replay(original) => {
                tx.commit().await?;
                return Ok(answer(original));
            }
            ResolutionBasis::Pending(pending) => pending,
        };
        let verified = verified?.ok_or(PresentationError::VersionConflict)?;
        require_same_plan_tx(&mut tx, &verified.run).await?;
        let stage = pending.admit(c, &verified.material)?;
        validate_p039_resolution_tx(&mut tx, approval_id, verified.p039.as_ref()).await?;

        let now = Utc::now();
        let action = if approved { "approve" } else { "reject" };
        // Recovery checks every committed lease against this shape. The complete
        // intent, with the material it names, is saved in the decision row.
        let intent = approval_lease_intent(approval_id, action);
        let expires = (now + chrono::Duration::seconds(300)).to_rfc3339();
        let acquired = command_idempotency::acquire_tx(
            &mut tx, &caller.principal_id, key, "approvals.resolve", &intent, 1, &expires,
        ).await?;
        anyhow::ensure!(acquired, PresentationError::IdempotencyConflict);
        record_command_journal_tx(&mut tx, journal).await?;
        // The approval row can settle only after the decision that names its material.
        presentation::record_resolution_tx(&mut tx, c, &caller.principal_id, &journal.id).await?;
        let decision = if approved { ApprovalDecision::Granted } else { ApprovalDecision::Rejected };
        approvals::resolve_tx(&mut tx, approval_id, decision.clone(), now, c.rationale.clone()).await?;
        let mut resumed_run = false;
        let status = if verified.has_post {
            stages::update_status_tx(&mut tx, stage, StageStatus::Running).await?;
            StageStatus::Running
        } else {
            stages::settle_tx(&mut tx, stage, StageSettlementKind::Completed, now).await?;
            if approved { resumed_run = runs::resume_granted_gate_tx(&mut tx, c.run_id, stage, approval_id).await?; }
            StageStatus::Completed
        };

        let advance_id = uuid::Uuid::new_v4().to_string();
        let requested_us = db::writer::owner::trace_mono_us();
        let advance = new_pending_work_item(
            advance_id.clone(), WorkItemKind::AdvanceRun,
            serde_json::json!({"run_id": c.run_id.to_string()}).to_string(), Some(c.run_id), None, now,
        );
        work_items::enqueue_coupled(&mut tx, &advance).await?;
        projections::refresh_approval_resolution_tx(&mut tx, c.run_id, &c.stage_id, now).await?;
        let refresh = scheduler::refresh_queue_summaries_for_notification_tx(
            &mut tx, &self.capacity_config, now, "command.ResolveApproval", 0,
        ).await?;
        let outcome = serde_json::json!({
            "approval_id": approval_id, "run_id": c.run_id, "stage_id": c.stage_id, "decision": action,
            "advance_work_item_id": advance_id, "journal_id": journal.id, "request_id": key,
        }).to_string();
        let committed = command_idempotency::commit_tx(&mut tx, &caller.principal_id, key, 1, &outcome).await?;
        anyhow::ensure!(committed, PresentationError::IdempotencyConflict);
        // matrix_row: p081.ui_operator.graphql_mutation.approval_action
        // The decision record adds a binding. It does not replace the audit row
        // that every approval owes at this boundary.
        let payload = serde_json::json!({
            "approval_id": approval_id, "run_id": c.run_id, "stage_id": c.stage_id, "decision": action,
            "request_version": c.request_version, "bundle_sha256": c.bundle_sha256,
        });
        self.audit_approval_resolution_tx(&mut tx, journal, caller, approved, &payload, now).await?;
        command_journal::complete_entry_tx(&mut tx, &journal.id, now).await?;
        tx.commit().await?;

        let acknowledged_us = db::writer::owner::trace_mono_us();
        self.work_queue.notify_ready();
        crate::work_queue::trace_advance_enqueued(
            Some(c.run_id), &advance_id, "command.ResolveApproval", Some(&journal.id), requested_us, acknowledged_us);
        db::pool::log_write_transaction("command.ResolveApproval", started);
        self.work_queue.publish_scheduler_notification(refresh);
        self.emit_stage_status(c.run_id, stage, status);
        if resumed_run { self.emit_run_status(c.run_id, RunStatus::Running); }
        let _ = self.events.send(DomainEvent::ApprovalResolved { approval_id, decision });
        Ok(answer(journal.id.clone()))
    }

    /// One audit row per allowed decision, in the settlement transaction.
    pub(super) async fn audit_approval_resolution_tx(
        &self,
        tx: &mut Transaction<'_, Postgres>,
        journal: &CommandJournalEntry,
        caller: &CallerContext,
        approved: bool,
        payload: &serde_json::Value,
        now: DateTime<Utc>,
    ) -> Result<()> {
        let audit_id = uuid::Uuid::now_v7().to_string();
        let (transport, row_id) = match caller.surface {
            domain::commands::CallerSurface::Graphql =>
                ("graphql_mutation", "p081.ui_operator.graphql_mutation.approval_action"),
            domain::commands::CallerSurface::Mcp =>
                ("mcp_tools_call", "p081.agent_operator.mcp_tools_call.command"),
        };
        let (policy_mode, fixture_version) = match &self.boundary_policy {
            Some(p) => (p.mode().to_string(), p.fixture_digest().to_string()),
            None => ("legacy_compat".to_string(), "embedded".to_string()),
        };
        let (payload, at) = (payload.to_string(), now.timestamp_millis());
        let entry = audit_log::AuditEntry {
            id: &audit_id,
            // The journal id stands in when the caller gave no request id,
            // because the column cannot be empty.
            request_id: journal.request_id.as_deref().filter(|s| !s.is_empty()).unwrap_or(&journal.id),
            timestamp_ms: at, event_type: "approval_resolved",
            principal_id: journal.caller_principal_id.as_deref(),
            principal_class: journal.caller_principal_class.as_deref(),
            caller_class: journal.caller_class.as_deref(), token_id: journal.token_id.as_deref(),
            transport, action_attempted: if approved { "approveApproval" } else { "rejectApproval" },
            decision: "allow", denial_reason_code: None, row_id: Some(row_id), env_gate_state: None,
            source_ip_hash_or_local_process_id: None, boundary_policy_mode: &policy_mode,
            fixture_version: &fixture_version, payload: &payload, original_payload_bytes: None,
            diagnostic_truncated: false, checkpoint_id: None, created_at_ms: at,
        };
        audit_log::append_tx(tx, &entry).await.map_err(|error| {
            warn!(%error, "audit_log append failed in ResolveApproval");
            error.context("audit_log append failed: failing closed per P081")
        })
    }
}

/// The intent that a caller key reserves for one approval, in both contracts.
pub(super) fn approval_lease_intent(approval: domain::ids::ApprovalId, action: &str) -> String {
    canonical_intent_hash(&[
        ("command", serde_json::Value::String("approvals.resolve".into())),
        ("approval_id", serde_json::Value::String(approval.to_string())),
        ("decision", serde_json::Value::String(action.into())),
    ])
}

/// Bind the compiled disposition to the frozen inputs it was compiled from.
/// Comparing both bodies and both digests also detects a torn snapshot update.
async fn require_same_plan_tx(tx: &mut Transaction<'_, Postgres>, run: &Run) -> Result<()> {
    let same: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM runs WHERE id=$1
           AND workflow_snapshot_json IS NOT DISTINCT FROM $2 AND workflow_snapshot_hash IS NOT DISTINCT FROM $3
           AND catalog_snapshot_json IS NOT DISTINCT FROM $4 AND catalog_snapshot_hash IS NOT DISTINCT FROM $5
           AND workflow_yaml_path IS NOT DISTINCT FROM $6 AND agent_catalog_yaml_path IS NOT DISTINCT FROM $7)",
    )
    .bind(run.id.to_string())
    .bind(run.workflow_snapshot_json.as_deref())
    .bind(run.workflow_snapshot_hash.as_deref())
    .bind(run.catalog_snapshot_json.as_deref())
    .bind(run.catalog_snapshot_hash.as_deref())
    .bind(run.workflow_yaml_path.as_deref())
    .bind(run.agent_catalog_yaml_path.as_deref())
    .fetch_one(&mut **tx)
    .await?;
    anyhow::ensure!(same, PresentationError::Unavailable);
    Ok(())
}
