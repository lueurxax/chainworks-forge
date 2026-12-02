//! Output-contract repair admission, dispatch and post-import settlement.

use super::*;

// boundary-no-op: Repair events retain their existing session authority and persisted field order.
pub(super) struct RepairSession<'a> {
    pub(super) executor: &'a BackgroundExecutor,
    pub(super) workspace: &'a str,
    pub(super) artifact_root: &'a str,
    pub(super) decision: Option<&'a SessionPolicyDecision>,
    pub(super) run_id: RunId,
    pub(super) stage_id: &'a str,
    pub(super) agent_id: &'a str,
    pub(super) execution_id: domain::ids::AgentExecutionId,
    pub(super) stage_execution_id: Option<domain::ids::StageExecutionId>,
}

pub(super) struct RepairInputs<'a> {
    pub(super) run: &'a domain::run::Run,
    pub(super) req: &'a acp::ExecutionRequest,
    pub(super) declared_outputs: &'a [DeclaredOutput],
    pub(super) expected_outputs: &'a [ExpectedOutputSpec],
    pub(super) generated_run_state: Option<&'a GeneratedRunStateOutput>,
    pub(super) original_fingerprint: Option<&'a WorktreeFingerprintV1>,
    pub(super) code_writer: bool,
    pub(super) operator_retry: bool,
    pub(super) caller_principal_id: Option<&'a str>,
}

#[derive(Default)]
pub(super) struct RepairOutcome {
    pub(super) turn_count: i64,
    pub(super) succeeded: bool,
    materialized: Option<(CommittedRepair, &'static str)>,
    pub(super) completion_attempted: bool,
    pub(super) completion_result: Option<String>,
    pub(super) text_capture: Option<acp::AcpCompletionTextCaptureMetadata>,
    pub(super) runtime_receipt: Option<acp::AcpRuntimeReceipt>,
    pub(super) prompt_receipt: Option<AgentExecutionRuntimePromptReceiptRecord>,
    pub(super) staged_materialization: Option<P090StagedRepairMaterialization>,
}

impl RepairSession<'_> {
    pub(super) async fn capture_fingerprint(
        &self,
        enabled: bool,
        generation: Option<&str>,
        phase: CapturePhase,
        baseline: Option<&WorktreeFingerprintV1>,
        warning: &'static str,
    ) -> (Option<WorktreeFingerprintV1>, Option<String>) {
        if !enabled {
            return (None, None);
        }
        match capture_worktree_fingerprint_v1(WorktreeFingerprintInput {
            worktree_root: PathBuf::from(self.workspace),
            run_id: self.run_id.to_string(),
            stage_execution_id: self
                .stage_execution_id
                .map(|id| id.to_string())
                .unwrap_or_else(|| self.stage_id.to_string()),
            agent_execution_id: self.execution_id.to_string(),
            session_generation_id: generation.unwrap_or("none").to_string(),
            capture_phase: phase,
            active_proposal_id: Some("088".to_owned()),
            baseline,
        })
        .await
        {
            Ok(fingerprint) => {
                let path = persist_p088_worktree_fingerprint(
                    self.artifact_root,
                    self.execution_id,
                    &fingerprint,
                )
                .await
                .ok();
                (Some(fingerprint), path)
            }
            Err(error) => {
                warn!(run_id = %self.run_id, stage_id = %self.stage_id, agent_id = %self.agent_id,
                        agent_execution_id = %self.execution_id, error = %error, "{}", warning);
                (None, None)
            }
        }
    }

    pub(super) async fn repair_outputs(
        &self,
        inputs: RepairInputs<'_>,
        declared_output_settlement: &mut Option<DeclaredOutputDiscoverySettlement>,
        result: &mut acp::ExecutionResult,
    ) -> Result<RepairOutcome> {
        let mut outcome = RepairOutcome::default();
        let Self {
            executor,
            workspace: _,
            artifact_root: _,
            decision: policy_decision,
            run_id,
            stage_id,
            agent_id,
            execution_id: agent_exec_id,
            stage_execution_id,
        } = *self;
        let RepairInputs {
            run,
            req,
            declared_outputs,
            expected_outputs,
            generated_run_state,
            original_fingerprint,
            code_writer,
            operator_retry,
            caller_principal_id,
        } = inputs;
        let provider = &req.provider;
        let worktree_write_enabled = req.worktree_write_enabled;
        let Some(settlement) = declared_output_settlement.as_ref() else {
            return Ok(outcome);
        };
        let captured = build_captured_outputs_from_discovery_decisions(
            &declared_outputs,
            &settlement.decisions,
            &settlement.accepted_payloads,
        );
        let mut validation = executor
            .validate_task_outputs_with_conflict_resolution_context(
                run_id, &stage_id, &agent_id, &captured,
            )
            .await?;
        enforce_generated_run_state_status(&mut validation, settlement);
        if !validation_summary_requires_output_contract_repair(&validation)
            || generated_run_state_failed(settlement)
        {
            return Ok(outcome);
        }
        if let Some(skip_classification) = output_contract_repair_skip_classification(
            &result.status,
            result.transcript_text.as_deref(),
            result.runtime_receipt.as_ref(),
        ) {
            warn!(
                run_id = %run_id,
                stage_id = %stage_id,
                agent_id = %agent_id,
                agent_execution_id = %agent_exec_id,
                failure_kind = %skip_classification.failure_kind,
                "Output contract repair skipped because provider failed before producing assistant output"
            );
            self.record(
                domain::session::SessionEventType::OutputContractRepairSkipped,
                serde_json::json!({
                    "failure_kind": skip_classification.failure_kind.to_string(),
                    "operator_action_hint": skip_classification.operator_action_hint.to_string(),
                    "retry_after": skip_classification.retry_after.map(|dt| dt.to_rfc3339()),
                    "reason": "provider_failed_before_assistant_output",
                }),
            )
            .await;
            return Ok(outcome);
        }
        let p088_work_change_kind =
            original_fingerprint.map(|fingerprint| fingerprint.summary.work_change_kind);
        let p088_completion_eligible = code_writer
            && (matches!(
                p088_work_change_kind,
                Some(WorkChangeKind::CurrentAttemptDiff)
            ) || operator_retry);
        let Some(session_generation_id) = result
            .session_generation_id
            .clone()
            .or_else(|| policy_decision.map(|decision| decision.generation.id.clone()))
        else {
            if code_writer {
                outcome.completion_result = Some("skipped_no_live_session".to_string());
            }
            warn!(
                run_id = %run_id,
                stage_id = %stage_id,
                agent_id = %agent_id,
                "Output contract repair skipped because no live session generation is available"
            );
            self.record(
                domain::session::SessionEventType::OutputContractRepairSkipped,
                serde_json::json!({
                    "failure_kind": "missing_session_generation",
                }),
            )
            .await;
            return Ok(outcome);
        };
        let failed_generic_repair_count = sessions::count_generation_events_for_agent_execution(
            &executor.pool,
            &session_generation_id,
            domain::session::SessionEventType::OutputContractRepairFailed,
            &agent_exec_id.to_string(),
        )
        .await
        .unwrap_or(0);
        let generic_repair_already_failed = p088_should_block_after_generic_repair_failed(
            code_writer,
            p088_completion_eligible,
            failed_generic_repair_count,
        );
        if generic_repair_already_failed {
            outcome.completion_result =
                Some("generic_repair_already_failed_completion_contract_required".to_string());
            warn!(
                run_id = %run_id,
                stage_id = %stage_id,
                agent_id = %agent_id,
                agent_execution_id = %agent_exec_id,
                session_generation_id = %session_generation_id,
                "P088 blocked ineligible code_writer completion attempt after failed generic repair"
            );
            self.record(
                domain::session::SessionEventType::OutputContractRepairSkipped,
                serde_json::json!({
                    "failure_kind": "generic_repair_already_failed_completion_contract_required",
                }),
            )
            .await;
            self.record(
                domain::session::SessionEventType::CodeWriterCompletionFailed,
                serde_json::json!({
                    "repair_turn_count": 0,
                    "result": "generic_repair_already_failed_completion_contract_required",
                }),
            )
            .await;
            return Ok(outcome);
        }
        // P079 MISSING-006 eligibility gates — skip the repair lane if the
        // run is in an ineligible state. Covers cancellation, approval-pending,
        // and active workflow conflict as required by the approved proposal.
        let p079_run_state_opt = db::repos::runs::find_by_id(&executor.pool, run_id)
            .await
            .ok()
            .flatten();
        let p079_run_is_cancelling = p079_run_state_opt
            .as_ref()
            .map(|r| {
                matches!(
                    r.status,
                    domain::run::RunStatus::Cancelling | domain::run::RunStatus::Cancelled
                )
            })
            .unwrap_or(false);
        // P079 gate: approval-pending — do not initiate repair while an
        // operator approval is outstanding; the run may transition before
        // repair completes, leaving a dangling in-progress lease.
        let p079_run_is_waiting_approval = p079_run_state_opt
            .as_ref()
            .map(|r| matches!(r.status, domain::run::RunStatus::WaitingApproval))
            .unwrap_or(false);
        // P079 gate: active workflow conflict — do not initiate repair
        // while a blocking conflict is unresolved. Repair outputs could be
        // invalidated by the pending conflict resolution decision.
        let p079_has_blocking_conflict =
            db::repos::workflow_conflicts::get_current_blocking_conflict(&executor.pool, run_id)
                .await
                .ok()
                .flatten()
                .is_some();
        // Combined ineligibility flag threaded into the dispatch block.
        let p079_run_is_cancelling =
            p079_run_is_cancelling || p079_run_is_waiting_approval || p079_has_blocking_conflict;

        // P079 recovery step: parse current-invocation transcript output
        // with the ACP envelope parser, then route candidates through the
        // same settlement and validation path as normal provider output.
        let mut p079_transcript_recovery_obj =
            p079_attempt_transcript_recovery_with_generated_run_state(
                result.transcript_text.as_deref(),
                &expected_outputs,
                &result.pre_prompt_expected_outputs,
                generated_run_state,
            );
        let mut p079_transcript_recovery_settlement: Option<DeclaredOutputDiscoverySettlement> =
            None;
        let mut p079_transcript_recovery_validation: Option<TaskValidationSummary> = None;
        if let Some(transcript_settlement) = p079_transcript_recovery_obj.settlement.clone() {
            let merged_transcript_settlement = declared_output_settlement
                .as_ref()
                .map(|original_settlement| {
                    merge_repair_discovery_settlements(original_settlement, &transcript_settlement)
                })
                .unwrap_or_else(|| transcript_settlement.clone());
            let transcript_captured = build_captured_outputs_from_discovery_decisions(
                &declared_outputs,
                &merged_transcript_settlement.decisions,
                &merged_transcript_settlement.accepted_payloads,
            );
            let transcript_validation = executor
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
                p079_transcript_recovery_obj.evidence.result_subtype = None;
                p079_transcript_recovery_obj.evidence.recovery_source =
                    Some(domain::output_contract_repair::RecoverySource::Transcript);
                p079_transcript_recovery_settlement = Some(merged_transcript_settlement);
                p079_transcript_recovery_validation = Some(transcript_validation);
            } else {
                p079_transcript_recovery_obj.evidence.result =
                    domain::output_contract_repair::TranscriptRecoveryResult::RejectedInvalid;
                p079_transcript_recovery_obj.evidence.result_subtype =
                    transcript_validation.failure_class.as_ref().map(|failure| {
                        match failure {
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
                        .to_string()
                    });
                p079_transcript_recovery_obj.evidence.recovery_source =
                    Some(domain::output_contract_repair::RecoverySource::Transcript);
            }
        }
        let p079_transcript_recovery_succeeded = matches!(
            p079_transcript_recovery_obj.evidence.result,
            domain::output_contract_repair::TranscriptRecoveryResult::Accepted
        );
        let p079_transcript_recovery_json_str =
            serde_json::to_string(&p079_transcript_recovery_obj.evidence).ok();

        let committed_repair = self
            .reserve(
                &provider,
                &session_generation_id,
                &declared_outputs,
                &validation.failure_class,
                p079_transcript_recovery_json_str,
                caller_principal_id,
            )
            .await;
        let Some(repair) = committed_repair else {
            error!(
                run_id = %run_id, stage_id = %stage_id, agent_execution_id = %agent_exec_id,
                lease_inserted = false,
                "P079 repair dispatch blocked: evidence row or lease not committed (fail-closed)"
            );
            return Ok(outcome);
        };
        let attempt_id = &repair.attempt_id;
        let lease_key = &repair.lease_key;
        let mut repair_req = req.clone();
        self.collect_plan_evidence(attempt_id, &req, &provider, &run.workspace_root)
            .await;
        repair_req.prompt = if p088_completion_eligible {
            code_writer_completion_repair_prompt(&validation, &declared_outputs)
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
        repair_req.session_generation_id = Some(session_generation_id.clone());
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
                        && r.status != domain::validation::ValidationStatus::Passed
                })
            })
            .map(|o| o.target_path.clone())
            .collect();
        repair_req.p079_repair_canonical_paths = Some(p079_failed_canonical_paths);
        let repair_prompt_text = repair_req.prompt.clone();
        let repair_prompt_bytes = repair_req.prompt.len();
        let failed_outputs = failed_output_validation_details(&validation);
        let p088_repair_prompt_artifact_path = if p088_completion_eligible {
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
        let p088_expected_output_snapshot = if p088_completion_eligible {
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
            outcome.completion_attempted = true;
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
        self.record(
            domain::session::SessionEventType::OutputContractRepairStarted,
            serde_json::json!({
                "failed_outputs": failed_outputs,
                "repair_prompt_bytes": repair_prompt_bytes,
            }),
        )
        .await;
        if p088_completion_eligible {
            self.record(
                domain::session::SessionEventType::CodeWriterCompletionStarted,
                serde_json::json!({
                    "repair_turn_count": 1,
                    "repair_prompt_bytes": repair_prompt_bytes,
                }),
            )
            .await;
        }

        let repair_guard_enabled = p088_completion_eligible && worktree_write_enabled;
        let (p088_pre_completion_repair_fingerprint, _) = self
            .capture_fingerprint(
                repair_guard_enabled,
                Some(&session_generation_id),
                CapturePhase::PreCompletionRepair,
                original_fingerprint,
                "P088 pre-completion repair worktree fingerprint capture failed",
            )
            .await;
        let skip = if p079_run_is_cancelling {
            let (status, action, lease_result, skip_reason) = if p079_run_is_waiting_approval {
                (
                    "skipped",
                    "operator_resolve_approval",
                    "skipped_ineligible",
                    "waiting_approval",
                )
            } else if p079_has_blocking_conflict {
                (
                    "skipped",
                    "operator_resolve_workflow_conflict",
                    "skipped_ineligible",
                    "blocking_workflow_conflict",
                )
            } else {
                (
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
            Some((
                status,
                action,
                None,
                lease_result,
                "P079: failed to settle ineligible repair event",
            ))
        } else if provider.eq_ignore_ascii_case("junie")
            && matches!(
                validation.failure_class,
                Some(domain::validation::ValidationFailureClass::ProviderModeMismatch)
            )
        {
            warn!(
                run_id = %run_id,
                stage_id = %stage_id,
                agent_execution_id = %agent_exec_id,
                "P079 repair dispatch skipped: Junie provider_mode_mismatch_risk \
                 (plan output detected; same-session repair not eligible)"
            );
            Some((
                "skipped",
                "manual_investigation",
                Some("blocked_provider_mode_mismatch"),
                "skipped_ineligible",
                "P079: failed to settle junie_mismatch_risk skip",
            ))
        } else if repair.advisory_only {
            // All advisory-only and unrecognized providers fail closed before dispatch.
            warn!(
                run_id = %run_id,
                stage_id = %stage_id,
                agent_execution_id = %agent_exec_id,
                "P079 repair dispatch: advisory_posture_not_enforceable — \
                 provider runs with full-access/bypassPermissions; enforceable \
                 sandbox required before production repair dispatch \
                 (SEC-P079-HIGH-003)"
            );
            Some((
                "skipped",
                "manual_investigation",
                None,
                "skipped_ineligible",
                "P079 advisory fail-closed: settlement error; \
                             lease may remain reserved until TTL sweep",
            ))
        } else {
            None
        };
        if let Some((status, action, settlement, lease_result, error_message)) = skip {
            let now = chrono::Utc::now().to_rfc3339();
            if let Err(e) = repair
                .settle(
                    &executor.pool,
                    status,
                    action,
                    settlement,
                    lease_result,
                    &now,
                )
                .await
            {
                error!(repair_attempt_id = %attempt_id, error = %e, "{}", error_message);
            }
            return Ok(outcome);
        }
        // Accepted transcript recovery settles without sending an ACP repair prompt.
        if p079_transcript_recovery_succeeded {
            info!(
                run_id = %run_id,
                stage_id = %stage_id,
                "P079 transcript recovery accepted; skipping same-session repair turn"
            );
            outcome.succeeded = true;
            if let (Some(transcript_settlement), Some(transcript_validation)) = (
                p079_transcript_recovery_settlement.take(),
                p079_transcript_recovery_validation.take(),
            ) {
                materialize_validated_discovery_decisions(
                    &declared_outputs,
                    &transcript_settlement,
                    &transcript_validation,
                    Some(&trusted_output_root_for_run(&run)),
                )?;
                *declared_output_settlement = Some(transcript_settlement);
                outcome.materialized =
                    Some((repair.clone(), "valid_outputs_from_transcript_recovery"));
                let p079_now = chrono::Utc::now().to_rfc3339();
                let transcript_json = serde_json::json!({
    "result": "accepted",
    "recovery_source": "transcript",
    "recovery_parser_version": domain::output_contract_repair::OutputContractRepairEvidence::RECOVERY_PARSER_VERSION,
}).to_string();
                if let Err(e) = ocr_repo::update_repair_event_subobjects(
                    &executor.pool,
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
            return Ok(outcome);
        }
        let dispatch_ts = chrono::Utc::now().to_rfc3339();
        if let Err(lease_err) = ocr_repo::transition_lease_to_prompt_sent(
            &executor.pool,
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
            return Ok(outcome);
        }
        match executor
            .acp
            .prompt_session(&session_generation_id, repair_req)
            .await
        {
            Ok(repair_result) => {
                outcome.turn_count += 1;
                if p088_completion_eligible {
                    outcome.text_capture = Some(repair_result.completion_text_capture.clone());
                    outcome.runtime_receipt = repair_result.runtime_receipt.clone();
                }
                if let Some(receipt) = &repair_result.runtime_receipt {
                    let record = self
                        .record_prompt_receipt(
                            receipt,
                            p088_completion_eligible,
                            outcome.turn_count,
                            &repair_prompt_text,
                            p088_repair_prompt_artifact_path.as_deref(),
                            p088_expected_output_snapshot.as_ref(),
                        )
                        .await;
                    if p088_completion_eligible {
                        outcome.prompt_receipt = record;
                    }
                }
                let p088_completion_repair_mutation_failure = if repair_guard_enabled {
                    let (observed, _) = self
                        .capture_fingerprint(
                            true,
                            Some(&session_generation_id),
                            CapturePhase::PostCompletionRepair,
                            p088_pre_completion_repair_fingerprint.as_ref(),
                            "P088 post-completion repair worktree fingerprint capture failed",
                        )
                        .await;
                    match observed {
                        Some(fingerprint) => {
                            (fingerprint.summary.current_attempt_changed_path_count > 0)
                                .then_some("unexpected_worktree_mutation_during_completion_repair")
                        }
                        None => Some("completion_repair_mutation_guard_unavailable"),
                    }
                } else {
                    None
                };
                if let Some(failure_kind) = p088_completion_repair_mutation_failure {
                    outcome.completion_result = Some(failure_kind.to_string());
                    warn!(
                        run_id = %run_id,
                        stage_id = %stage_id,
                        agent_id = %agent_id,
                        agent_execution_id = %agent_exec_id,
                        session_generation_id = %session_generation_id,
                        failure_kind,
                        "P088 completion repair rejected by mutation guard"
                    );
                    self.record(
                        domain::session::SessionEventType::OutputContractRepairFailed,
                        serde_json::json!({
                            "failure_kind": failure_kind,
                        }),
                    )
                    .await;
                    if p088_completion_eligible {
                        self.record(
                            domain::session::SessionEventType::CodeWriterCompletionFailed,
                            serde_json::json!({
                                "repair_turn_count": outcome.turn_count,
                                "result": "failed_unexpected_worktree_mutation",
                                "failure_kind": failure_kind,
                            }),
                        )
                        .await;
                    }
                } else {
                    let repair_settlement =
                        build_declared_output_discovery_settlement_with_generated_run_state(
                            &expected_outputs,
                            &repair_result.discovered_artifacts,
                            &repair_result.pre_prompt_expected_outputs,
                            &StdDiscoveryFilesystem,
                            generated_run_state,
                        );
                    let repair_captured = build_captured_outputs_from_discovery_decisions(
                        &declared_outputs,
                        &repair_settlement.decisions,
                        &repair_settlement.accepted_payloads,
                    );
                    let merged_repair_settlement = declared_output_settlement
                        .as_ref()
                        .map(|original_settlement| {
                            merge_repair_discovery_settlements(
                                original_settlement,
                                &repair_settlement,
                            )
                        })
                        .unwrap_or_else(|| repair_settlement.clone());
                    let merged_repair_captured =
                        merge_repair_captured_outputs(&captured, &repair_captured);
                    let (
                        repair_found_count,
                        repair_missing_count,
                        repair_stale_count,
                        repair_rejected_count,
                    ) = output_discovery_decision_counts(&repair_settlement.decisions);
                    let repair_validation = executor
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
                            outcome.turn_count,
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
                        repair_validation.failure_class.is_some() && repair_found_count > 0;
                    outcome.staged_materialization = staged_repair_materialization;
                    *declared_output_settlement = Some(merged_repair_settlement);
                    if repair_validation.failure_class.is_none() {
                        // P079: mark that the repair turn produced
                        // valid outputs so import_declared_contract_outputs
                        // records ValidOutputsFromRepair, not
                        // ValidOutputsFromCompletedExecution.
                        outcome.succeeded = true;
                        if p088_completion_eligible {
                            outcome.completion_result = Some("succeeded".to_string());
                        }
                        // P079-SEC-HIGH-001: extract permission
                        // decisions before repair_result is moved.
                        let p079_perm_decisions_accepted = repair_result
                            .runtime_receipt
                            .as_ref()
                            .map(|r| p079_permission_decisions_from_receipt(r));
                        merge_contract_repair_result(result, repair_result);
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
                        self.record(
                            domain::session::SessionEventType::OutputContractRepairSucceeded,
                            serde_json::json!({
                                "repair_found_count": repair_found_count,
                                "repair_missing_count": repair_missing_count,
                                "repair_stale_count": repair_stale_count,
                                "repair_rejected_count": repair_rejected_count,
                            }),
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
                        materialize_validated_discovery_decisions(
                            &declared_outputs,
                            &repair_settlement,
                            &repair_validation,
                            Some(&trusted_output_root_for_run(&run)),
                        )?;
                        // P079: update evidence row to recovered only
                        // after materialization succeeds.
                        // SEC-MED-001: use explicit error handling so
                        // failures are visible in logs; a silent
                        // best-effort swallow can leave in_progress
                        // evidence rows that confuse operator readback.
                        let p079_now = chrono::Utc::now().to_rfc3339();
                        let repair_json = serde_json::json!({
                            "result": "accepted",
                            "turn_count": outcome.turn_count,
                            "repair_attempt_id": attempt_id,
                        })
                        .to_string();
                        if let Err(e) = ocr_repo::update_repair_event_subobjects(
                            &executor.pool,
                            attempt_id,
                            Some(&repair_json),
                            None,
                            None,
                            p079_perm_decisions_accepted.as_deref(),
                            true,
                            false,
                            &p079_now,
                        )
                        .await
                        {
                            error!(
                                repair_attempt_id = %attempt_id,
                                error = %e,
                                "P079: failed to update repair event subobjects; evidence may be incomplete"
                            );
                        }
                        outcome.materialized = Some((repair.clone(), "valid_outputs_from_repair"));
                        if p088_completion_eligible {
                            self.record(
                                domain::session::SessionEventType::CodeWriterCompletionSucceeded,
                                serde_json::json!({
                                    "repair_turn_count": outcome.turn_count,
                                    "result": "succeeded",
                                    "repair_found_count": repair_found_count,
                                    "repair_missing_count": repair_missing_count,
                                    "repair_stale_count": repair_stale_count,
                                    "repair_rejected_count": repair_rejected_count,
                                }),
                            )
                            .await;
                        }
                    } else {
                        if p088_completion_eligible {
                            outcome.completion_result = Some(if repair_materialized_partially {
                                "partial_outputs_materialized_missing_outputs".to_string()
                            } else {
                                "failed_missing_outputs".to_string()
                            });
                        }
                        let repair_failed_outputs =
                            failed_output_validation_details(&repair_validation);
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
                        self.record(
                            domain::session::SessionEventType::OutputContractRepairFailed,
                            serde_json::json!({
                                "failure_kind": "validation_failed",
                                "failure_summary": repair_validation.failure_summary,
                                "repair_found_count": repair_found_count,
                                "repair_missing_count": repair_missing_count,
                                "repair_stale_count": repair_stale_count,
                                "repair_rejected_count": repair_rejected_count,
                                "failed_outputs": repair_failed_outputs,
                            }),
                        )
                        .await;
                        // P079: update evidence row to blocked.
                        // SEC-MED-001: explicit error handling so failures are
                        // visible in logs rather than silently swallowed.
                        let p079_now = chrono::Utc::now().to_rfc3339();
                        let repair_json = serde_json::json!({
                            "result": "rejected_invalid",
                            "turn_count": outcome.turn_count,
                            "repair_attempt_id": attempt_id,
                        })
                        .to_string();
                        // Persist permission decisions from the repair turn receipt.
                        let perm_decisions_json = repair_result
                            .runtime_receipt
                            .as_ref()
                            .map(|r| p079_permission_decisions_from_receipt(r));
                        if let Err(e) = ocr_repo::update_repair_event_subobjects(
                            &executor.pool,
                            attempt_id,
                            Some(&repair_json),
                            None,
                            None,
                            perm_decisions_json.as_deref(),
                            true,
                            false,
                            &p079_now,
                        )
                        .await
                        {
                            error!(
                                repair_attempt_id = %attempt_id,
                                error = %e,
                                "P079: failed to update blocked repair event subobjects; evidence may be incomplete"
                            );
                        }
                        let p079_final_settlement = match &repair_validation.failure_class {
                            Some(
                                domain::validation::ValidationFailureClass::InvalidRequiredOutputs,
                            ) => "blocked_invalid_required_outputs",
                            Some(
                                domain::validation::ValidationFailureClass::ProviderModeMismatch,
                            ) => "blocked_provider_mode_mismatch",
                            _ => "blocked_missing_required_outputs",
                        };
                        if let Err(e) = repair
                            .settle(
                                &executor.pool,
                                "blocked",
                                "inspect_repair_evidence",
                                Some(p079_final_settlement),
                                "rejected_invalid",
                                &p079_now,
                            )
                            .await
                        {
                            error!(
                                repair_attempt_id = %attempt_id,
                                lease_key = %lease_key,
                                error = %e,
                                "P079: failed to atomically settle blocked repair event+lease; evidence may show stale in_progress"
                            );
                        }
                        if p088_completion_eligible {
                            self.record(
                                domain::session::SessionEventType::CodeWriterCompletionFailed,
                                serde_json::json!({
                                    "repair_turn_count": outcome.turn_count,
                                    "result": "failed_missing_outputs",
                                    "failure_kind": "validation_failed",
                                    "failure_summary": repair_validation.failure_summary,
                                    "repair_found_count": repair_found_count,
                                    "repair_missing_count": repair_missing_count,
                                    "repair_stale_count": repair_stale_count,
                                    "repair_rejected_count": repair_rejected_count,
                                    "failed_outputs": repair_failed_outputs,
                                }),
                            )
                            .await;
                        }
                    }
                }
            }
            Err(error) => {
                // P079-SEC-HIGH-001: distinguish unsafe_continuation
                // (posture denial) from generic transport errors.
                let repair_receipt = acp::runtime_receipt_from_error(&error);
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
                    outcome.completion_result = Some("failed_missing_outputs".to_string());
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
                self.record(
                    domain::session::SessionEventType::OutputContractRepairFailed,
                    serde_json::json!({
                        "failure_kind": failure_kind,
                        // SEC-P079-003: redact raw transport errors before persistence
                        // to prevent prompt fragments or credential-like text leaking
                        // through session event, GraphQL, or MCP readback paths.
                        "error": p079_redact_transport_error(&error.to_string()),
                    }),
                )
                .await;
                // P079: update evidence row (best-effort for subobjects;
                // atomic for terminal status + lease — DEFECT-004 fix).
                let p079_now = chrono::Utc::now().to_rfc3339();
                // Persist repair JSON + permission decisions (best-effort, before tx).
                let perm_decisions_json =
                    repair_receipt.map(|r| p079_permission_decisions_from_receipt(r));
                let repair_json = serde_json::json!({
    "result": if is_unsafe_continuation { "rejected_invalid" } else { "failed_transport" },
    "turn_count": outcome.turn_count,
    "repair_attempt_id": attempt_id,
    "failure_subtype": if is_unsafe_continuation { "unsafe_continuation" } else { "transport_error" },
}).to_string();
                if let Err(e) = ocr_repo::update_repair_event_subobjects(
                    &executor.pool,
                    attempt_id,
                    Some(&repair_json),
                    None,
                    None,
                    perm_decisions_json.as_deref(),
                    true,
                    false,
                    &p079_now,
                )
                .await
                {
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
                        &executor.pool,
                        attempt_id,
                        "unsafe_continuation",
                        &p079_now,
                    )
                    .await
                    {
                        error!(
                            repair_attempt_id = %attempt_id,
                            error = %e,
                            "P079 failed to update initial_failure_subtype for unsafe_continuation"
                        );
                    }
                }
                if let Err(e) = repair
                    .settle(
                        &executor.pool,
                        p079_status,
                        recommended_action,
                        Some(p079_final_settlement),
                        lease_result,
                        &p079_now,
                    )
                    .await
                {
                    error!(
                        repair_attempt_id = %attempt_id,
                        lease_key = %lease_key,
                        p079_status = p079_status,
                        error = %e,
                        "P079 failed to atomically settle terminal event and lease"
                    );
                }
                if p088_completion_eligible {
                    self.record(
                        domain::session::SessionEventType::CodeWriterCompletionFailed,
                        serde_json::json!({
                            "repair_turn_count": outcome.turn_count,
                            "result": "failed_missing_outputs",
                            "failure_kind": failure_kind,
                            // SEC-P079-LOW-002: redact raw transport error on the P088
                            // completion event for the same reason as the P079 repair
                            // event above; provider errors can contain prompt fragments
                            // or paths that must not reach P088 readback paths.
                            "error": p079_redact_transport_error(&error.to_string()),
                        }),
                    )
                    .await;
                }
            }
        }
        Ok(outcome)
    }

    async fn record_prompt_receipt(
        &self,
        receipt: &acp::AcpRuntimeReceipt,
        completion: bool,
        turn: i64,
        prompt_text: &str,
        prompt_path: Option<&str>,
        snapshot: Option<&(String, String)>,
    ) -> Option<AgentExecutionRuntimePromptReceiptRecord> {
        let (kind, template, warning) = if completion {
            (
                "code_writer_completion_repair",
                "code_writer_completion_repair_v1",
                "Failed to persist P088 completion repair runtime receipt",
            )
        } else {
            (
                "output_contract_repair",
                "output_contract_repair_v1",
                "Failed to persist output contract repair runtime receipt",
            )
        };
        let record = runtime_prompt_receipt_record_from_receipt(
            self.execution_id,
            receipt,
            chrono::Utc::now(),
            kind,
            turn,
            template,
            "1",
            prompt_text,
            "missing_required_outputs",
            prompt_path,
            snapshot.map(|v| v.0.as_str()),
            snapshot.map(|v| v.1.as_str()),
        )
        .ok()?;
        if let Err(error) =
            agent_execution_runtime_receipts::upsert_prompt_receipt(&self.executor.pool, &record)
                .await
        {
            warn!(run_id = %self.run_id, stage_id = %self.stage_id, agent_id = %self.agent_id,
                  agent_execution_id = %self.execution_id, error = %error, "{}", warning);
        }
        Some(record)
    }

    async fn collect_plan_evidence(
        &self,
        attempt_id: &str,
        req: &acp::ExecutionRequest,
        provider: &str,
        run_workspace: &str,
    ) {
        let Some(meta_root) = req.chainworks_meta_root.as_deref() else {
            return;
        };
        let meta_root_abs = p079_resolve_meta_root_abs(meta_root, &req.workspace_root);
        // P079 approved contract: directory uses agent_execution_id.
        let plan_ev_dir = meta_root_abs
            .join("output_contract_repair")
            .join(self.execution_id.to_string())
            .join("plan_evidence");
        // Defense-in-depth: assert plan_ev_dir is inside meta_root_abs
        // before any filesystem operation (path traversal guard).
        let plan_ev_in_boundary = plan_ev_dir.starts_with(&meta_root_abs);
        if !plan_ev_in_boundary {
            warn!(
                run_id = %self.run_id,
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
        let dir_ok = match sec001_mkdirall_dirfd_unix(&plan_ev_dir) {
            Err(e) => {
                warn!(
                    run_id = %self.run_id,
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
                if unsafe { libc::fchmod(dir_fd.as_raw_fd(), 0o700) } < 0 {
                    warn!(
                        run_id = %self.run_id,
                        path = %plan_ev_dir.display(),
                        error = %std::io::Error::last_os_error(),
                        "P079: fchmod 0700 on plan_evidence directory failed"
                    );
                }
                true
            }
        };
        #[cfg(not(unix))]
        let dir_ok = match std::fs::create_dir_all(&plan_ev_dir) {
            Err(e) => {
                warn!(
                    run_id = %self.run_id,
                    repair_attempt_id = %attempt_id,
                    path = %plan_ev_dir.display(),
                    error = %e,
                    "P079: failed to create plan_evidence directory (non-fatal)"
                );
                false
            }
            Ok(()) => true,
        };

        if !dir_ok || !plan_ev_in_boundary {
            return;
        }
        let family = if provider.to_lowercase() == "junie" {
            "junie"
        } else {
            "unknown"
        };
        let Some(evidence) = p079_collect_plan_evidence(
            family,
            run_workspace,
            &meta_root_abs,
            &plan_ev_dir,
            &self.execution_id.to_string(),
        ) else {
            return;
        };
        info!(run_id = %self.run_id, stage_id = %self.stage_id, paths = ?evidence.paths,
              redactions = ?evidence.redactions_applied, "P079: plan evidence collected");
        if let Ok(json) = serde_json::to_string(&evidence) {
            let at = chrono::Utc::now().to_rfc3339();
            if let Err(e) =
                ocr_repo::update_plan_evidence(&self.executor.pool, attempt_id, &json, &at).await
            {
                warn!(run_id = %self.run_id, repair_attempt_id = %attempt_id, error = %e,
                    "P079: failed to persist plan evidence to DB (non-fatal)");
            }
        }
    }

    /// A repair may proceed only after its evidence and reserved lease commit together.
    async fn reserve(
        &self,
        provider: &str,
        session_generation_id: &str,
        declared_outputs: &[DeclaredOutput],
        failure_class: &Option<domain::validation::ValidationFailureClass>,
        transcript_recovery_json: Option<String>,
        caller_principal_id: Option<&str>,
    ) -> Option<CommittedRepair> {
        let initial_failure_class = match failure_class {
            Some(domain::validation::ValidationFailureClass::NoOutputProduced) => {
                "no_output_produced"
            }
            Some(domain::validation::ValidationFailureClass::EmptyOutput) => "empty_output",
            Some(domain::validation::ValidationFailureClass::MissingRequiredOutputs) => {
                "missing_required_outputs"
            }
            Some(domain::validation::ValidationFailureClass::InvalidRequiredOutputs) => {
                "invalid_required_outputs"
            }
            Some(domain::validation::ValidationFailureClass::ProviderModeMismatch) => {
                "provider_mode_mismatch"
            }
            _ => "output_contract_mismatch",
        };
        let (provider_family, recognized) = match provider.to_lowercase().as_str() {
            "claude" | "claude-code" | "anthropic" => ("claude", true),
            "codex" | "openai" => ("codex", true),
            "gemini" | "google" => ("gemini", true),
            "junie" => ("junie", true),
            "auggie" => ("auggie", true),
            "fixture" | "test" | "mock" => ("fixture", true),
            _ => ("fixture", false),
        };
        // The database accepts a fixed family vocabulary. Unknown providers cannot dispatch repair.
        let advisory_only =
            !recognized || !p079_provider_supports_enforced_permissions(provider_family);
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
        let stage_execution = self
            .stage_execution_id
            .map(|id| id.to_string())
            .unwrap_or_else(|| self.stage_id.to_string());
        // An empty frozen fallback hash is part of the persisted repair key.
        let key_input = format!(
            "{}:{}:{}:output_contract_repair.v1:",
            self.run_id, stage_execution, self.execution_id
        );
        let p079_computed_lease_key = format!("{:x}", Sha256::digest(key_input.as_bytes()));
        let p079_lease_idempotency = uuid::Uuid::new_v4().to_string();
        let p079_event = domain::output_contract_repair::OutputContractRepairEventRow {
            repair_attempt_id: p079_new_attempt_id.clone(),
            schema_version: domain::output_contract_repair::OutputContractRepairEvidence::SCHEMA_VERSION.to_string(),
            run_id: self.run_id.to_string(),
            stage_execution_id: stage_execution.clone(),
            agent_execution_id: self.execution_id.to_string(),
            session_generation_id: session_generation_id.to_owned(),
            role: self.agent_id.to_string(),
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
            transcript_recovery_json: transcript_recovery_json,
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
            + chrono::Duration::seconds(
                domain::output_contract_repair::DEFAULT_REPAIR_LEASE_SECONDS,
            );
        let p079_lease_row = domain::output_contract_repair::OutputContractRepairLeaseRow {
            lease_key: p079_computed_lease_key.clone(),
            schema_version: "output_contract_repair_leases_v1".to_string(),
            repair_event_id: p079_new_attempt_id.clone(),
            run_id: self.run_id.to_string(),
            stage_execution_id: stage_execution.clone(),
            parent_agent_execution_id: self.execution_id.to_string(),
            lease_kind: domain::output_contract_repair::LeaseKind::Repair,
            lease_state: domain::output_contract_repair::LeaseState::Reserved,
            settled_result: None,
            reclamation_reason: None,
            frozen_fallback_policy_hash: None,
            idempotency_token: p079_lease_idempotency.clone(),
            // Internal engine repairs use the named system principal.
            lease_owner_principal_id: caller_principal_id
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
            &self.executor.pool,
            &p079_event,
            &p079_lease_row,
        )
        .await
        {
            Ok(()) => Some(CommittedRepair {
                attempt_id: p079_new_attempt_id,
                lease_key: p079_computed_lease_key,
                advisory_only,
            }),
            Err(insert_err) => {
                // P079-SEC-HIGH-003: fail closed — do not dispatch repair turn
                // without durable evidence + lease rows.
                error!(
                    run_id = %self.run_id,
                    stage_id = %self.stage_id,
                    agent_execution_id = %self.execution_id,
                    error = %insert_err,
                    "P079 repair event+lease atomic insert failed; repair blocked (fail-closed)"
                );
                None
            }
        }
    }

    async fn record(
        &self,
        event_type: domain::session::SessionEventType,
        fields: serde_json::Value,
    ) {
        use domain::session::SessionEventType::*;
        let Some(decision) = self.decision else {
            return;
        };
        let mut details = serde_json::json!({
            "agent_execution_id": self.execution_id.to_string(),
            "stage_execution_id": self.stage_execution_id.map(|id| id.to_string()),
        });
        let (serde_json::Value::Object(target), serde_json::Value::Object(extra)) =
            (&mut details, fields)
        else {
            unreachable!("repair event details are constructed as a JSON object");
        };
        target.extend(extra);
        if matches!(
            event_type,
            CodeWriterCompletionStarted
                | CodeWriterCompletionSucceeded
                | CodeWriterCompletionFailed
        ) {
            target.insert(
                "session_generation_id".into(),
                serde_json::Value::String(decision.generation.id.clone()),
            );
        }
        let event = domain::session::SessionEvent {
            id: uuid::Uuid::new_v4().to_string(),
            lineage_id: decision.lineage.id.clone(),
            generation_id: decision.generation.id.clone(),
            event_type,
            recorded_at: chrono::Utc::now(),
            details_json: Some(details.to_string()),
        };
        if let Err(error) = sessions::insert_event(&self.executor.pool, &event).await {
            warn!(run_id = %self.run_id, stage_id = %self.stage_id, agent_id = %self.agent_id,
                  session_generation_id = %decision.generation.id, error = %error,
                  "Failed to persist output contract repair session event");
        } else {
            let _ = self
                .executor
                .events
                .send(domain::events::DomainEvent::SessionEventRecorded {
                    run_id: self.run_id,
                });
        }
    }
}

#[derive(Clone)]
struct CommittedRepair {
    advisory_only: bool,
    attempt_id: String,
    lease_key: String,
}
impl RepairOutcome {
    pub(super) async fn settle_after_import(
        &self,
        pool: &SqlitePool,
        disposition: domain::agent::AgentOutputSettlement,
    ) {
        let Some((repair, recovered_settlement)) = &self.materialized else {
            return;
        };
        let now = chrono::Utc::now().to_rfc3339();
        let cas_rejected = disposition == domain::agent::AgentOutputSettlement::IgnoredLateOutputs;
        let (status, action, settlement, lease_result) = if cas_rejected {
            (
                "blocked",
                "manual_investigation",
                "ignored_late_outputs",
                "failed_transport",
            )
        } else {
            ("recovered", "continue", *recovered_settlement, "accepted")
        };
        if let Err(e) = repair
            .settle(pool, status, action, Some(settlement), lease_result, &now)
            .await
        {
            error!(
                repair_attempt_id = %repair.attempt_id,
                lease_key = %repair.lease_key,
                cas_rejected,
                error = %e,
                "P079: post-CAS terminal settle failed; evidence may be stale"
            );
        }
    }
}

impl CommittedRepair {
    async fn settle(
        &self,
        pool: &SqlitePool,
        status: &str,
        action: &str,
        settlement: Option<&str>,
        lease_result: &str,
        now: &str,
    ) -> anyhow::Result<()> {
        ocr_repo::settle_terminal_event_and_lease(
            pool,
            &self.attempt_id,
            &self.lease_key,
            status,
            status,
            action,
            settlement,
            lease_result,
            now,
        )
        .await
    }
}
