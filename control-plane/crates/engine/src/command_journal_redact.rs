//! Per-variant redaction of serialized `Command` JSON before it is written
//! to the `command_journal` table.
//!
//! # Contract — Proposal 029 §8.1 authoritative matrix
//!
//! Each `Command` variant has an explicit `redact` / `preserve` / `omit`
//! decision per payload field:
//!
//! - **`preserve`** — keep field value verbatim (needed for audit replay or
//!   identity linkage, e.g. `run_id`, `stage_id`).
//! - **`redact`** — replace value with the literal string `"[REDACTED]"`
//!   while preserving key presence and type shape.
//! - **`omit`** — drop the field from the serialized JSON entirely.
//!
//! The journal policy below lists each command's sensitive fields in their
//! serialized names. Identity fields and other operator audit data are preserved.
//!
//! # Fail-closed rule
//!
//! The policy matches **exhaustively** on the `Command` enum.
//! Adding a new `Command` variant forces a compile error here until the
//! author records an explicit matrix decision — there is no silent default.
//! `test_redaction_matrix_covers_all_command_variants` is the runtime proof
//! that every known variant produces a non-panicking redacted output.
//!
//! Called inside `CommandHandler::handle` immediately after
//! `serde_json::to_string(&cmd)` and before `command_journal::record`.

use domain::commands::Command;
use serde_json::Value;

/// Canonical redaction marker. Tests key off this exact string.
pub const REDACTED: &str = "[REDACTED]";

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum JournalOwner {
    Command,
    Handler,
}

pub(crate) struct JournalPolicy {
    pub name: &'static str,
    pub run_id: Option<domain::ids::RunId>,
    pub owner: JournalOwner,
    redacted_fields: &'static [&'static str],
}

impl JournalPolicy {
    pub(crate) fn for_command(command: &Command) -> Self {
        // Each command declares who writes its journal entry, its run scope and
        // its private fields. The match is exhaustive as new commands are added.
        macro_rules! policies {
            ($($owner:ident { $($variant:ident($data:pat) => $run:expr, $fields:expr;)+ })+) => {
                match command {
                    $($(Command::$variant($data) => Self {
                        name: stringify!($variant),
                        run_id: $run,
                        owner: JournalOwner::$owner,
                        redacted_fields: $fields,
                    },)+)+
                }
            };
        }
        policies! {
            Command {
                CreateIdea(_) => None, &[];
                StartRun(_) => None, &["delivery_configuration_json"];
                ApproveStage(c) => Some(c.run_id), &["comment"];
                RejectStage(c) => Some(c.run_id), &["comment"];
                RetryStage(c) => Some(c.run_id), &["operator_instruction"];
                ConsumeProviderQuotaHold(c) => Some(c.run_id), &[];
                ResolveWorkflowConflictTransition(c) => Some(c.run_id), &["operator_instruction"];
                ExtendWorkflowLoopBudget(c) => Some(c.run_id), &[];
                OverrideLegacyDiscoveryPolicy(c) => Some(c.run_id), &[];
                MainSyncRequest(c) => Some(c.run_id), &[];
                MainSyncRetry(c) => Some(c.run_id), &[];
                MainSyncSetRunOverride(c) => Some(c.run_id), &[];
                MainSyncRepairState(c) => Some(c.run_id), &[];
                MainSyncRecordRecoveryDecision(c) => Some(c.run_id), &[];
                KnowledgeCapsuleIgnore(c) => Some(c.run_id), &[];
                RetrofitCatalogSnapshot(c) => Some(c.run_id), &[];
                ResumeEscalationDeadline(c) => Some(c.run_id), &["reason"];
                ResumeEscalationChain(c) => Some(c.run_id), &["reason", "operator_instruction"];
                CancelRun(c) => Some(c.run_id), &[];
                RetryRun(c) => Some(c.run_id), &[];
                ResetSession(c) => Some(c.run_id), &[];
                RunStewardAnalysis(_) => None, &[];
                ResolveLeadMediationConfirmation(c) => Some(c.run_id), &["comment"];
                ResolveApproval(c) => Some(c.run_id), &["rationale"];
                SettleProposalGate(c) => Some(c.run_id), &["reason", "receipt_json"];
                ShutdownProviderSession(_) => None, &["reason"];
                P083RollbackExecution(_) => None, &["reason"];
                P083SetEnforcementMode(_) => None, &["reason"];
                ForceReconcileSideEffect(_) => None, &["decision_json"];
                MarkProviderSessionProcessAbsent(_) => None, &[];
            }
            Handler {
                OverrideArtifactContract(c) => Some(c.run_id), &[];
            }
        }
    }

    pub(crate) fn redact(&self, payload_json: &str) -> String {
        let mut value: Value = match serde_json::from_str(payload_json) {
            Ok(v) => v,
            Err(_) => return payload_json.to_string(),
        };

        if let Some(obj) = inner_payload_mut(&mut value) {
            for field in self.redacted_fields {
                redact_field_if_present(obj, field);
            }
        }

        serde_json::to_string(&value).unwrap_or_else(|_| payload_json.to_string())
    }
}

/// Apply the journal policy to a serialized command. Invalid JSON passes through unchanged.
pub fn redact_for_journal(cmd: &Command, payload_json: &str) -> String {
    JournalPolicy::for_command(cmd).redact(payload_json)
}

/// Reach into the single-key object wrapper that `serde` produces for
/// externally-tagged enums and return a mutable reference to the inner
/// fields object. Returns `None` if the shape is unexpected (defensive).
fn inner_payload_mut(value: &mut Value) -> Option<&mut serde_json::Map<String, Value>> {
    let obj = value.as_object_mut()?;
    // There should be exactly one key — the variant name.
    let (_variant_name, inner) = obj.iter_mut().next()?;
    inner.as_object_mut()
}

/// Replace the value at `field` with the `[REDACTED]` string marker,
/// **only if the field is currently a non-null string-ish value**. Null
/// fields stay null so audit readers can tell the value was genuinely
/// absent rather than hidden.
fn redact_field_if_present(obj: &mut serde_json::Map<String, Value>, field: &str) {
    if let Some(existing) = obj.get(field) {
        // Preserve null (genuine absence). Redact any other present value.
        if !existing.is_null() {
            obj.insert(field.to_string(), Value::String(REDACTED.to_string()));
        }
    }
}

// ───────────────────────────────────────────────────────────────────────
// Tests — each variant's matrix decision is pinned by a focused test.
// Names must match the authoritative list in Proposal 029 §8.1 / §9.1.
// ───────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use domain::commands::{
        ApprovalResolutionDecision, ApproveStageCmd, CancelRunCmd, Command,
        ConsumeProviderQuotaHoldCmd, ExtendWorkflowLoopBudgetCmd, KnowledgeCapsuleIgnoreCmd,
        MainSyncMode, MainSyncRecordRecoveryDecisionCmd, MainSyncRecoveryDecision,
        MainSyncRepairStateCmd, MainSyncRequestCmd, MainSyncRetryCmd, MainSyncSetRunOverrideCmd,
        MainSyncTriggerReason, OverrideLegacyDiscoveryPolicyCmd, RejectStageCmd, ResetSessionCmd,
        ResolveApprovalCmd, ResolveLeadMediationConfirmationCmd,
        ResolveWorkflowConflictTransitionCmd, ResumeEscalationChainCmd,
        ResumeEscalationDeadlineCmd, RetrofitCatalogSnapshotCmd, RetryStageCmd,
        RunStewardAnalysisCmd, StartRunCmd, WorkflowLoopBudgetExtensionCmd,
    };
    use domain::discovery::LegacyBroadDiscoveryPolicy;
    use domain::ids::{IdeaId, RunId, StageExecutionId};
    use domain::mediation::MediationConfirmationDecision;
    use serde_json::Value;

    fn round_trip(cmd: &Command) -> Value {
        let raw = serde_json::to_string(cmd).expect("command serializes");
        let redacted = redact_for_journal(cmd, &raw);
        serde_json::from_str(&redacted).expect("redacted output is valid json")
    }

    fn inner<'a>(v: &'a Value) -> &'a Value {
        v.as_object()
            .expect("command json is an object")
            .values()
            .next()
            .expect("single-variant object")
    }

    fn sample_start_run(with_delivery: bool) -> Command {
        Command::StartRun(StartRunCmd {
            idea_id: IdeaId::new(),
            workflow_id: "wf-1".into(),
            workflow_title: "Workflow One".into(),
            workspace_root: "/tmp/ws".into(),
            artifact_root: "/tmp/art".into(),
            delivery_configuration_json: if with_delivery {
                Some(r#"{"repo_identifier":"acme/secret","repo_root":"/srv/repos/acme","target_branch":"release/x"}"#.into())
            } else {
                None
            },
            workflow_yaml_path: "examples/workflows/w.yaml".into(),
            agent_catalog_yaml_path: "examples/agents/a.yaml".into(),
            review_routing_json: None,
            rollout_contract_preflight_policy_json: None,
            closeout_readiness_mode: None,
        })
    }

    // ── StartRun ─────────────────────────────────────────────────────

    #[test]
    fn test_redact_start_run_redacts_delivery_configuration_json() {
        let cmd = sample_start_run(true);
        let v = round_trip(&cmd);
        let inner = inner(&v);
        assert_eq!(
            inner["delivery_configuration_json"],
            Value::String(REDACTED.to_string()),
            "delivery_configuration_json must be replaced by [REDACTED]"
        );
        // Audit must NOT be able to recover the original sensitive payload.
        let serialized = serde_json::to_string(&v).unwrap();
        assert!(!serialized.contains("acme/secret"));
        assert!(!serialized.contains("/srv/repos/acme"));
        assert!(!serialized.contains("release/x"));
    }

    #[test]
    fn test_redact_start_run_preserves_ids_and_paths() {
        let cmd = sample_start_run(true);
        let original: Value = serde_json::from_str(&serde_json::to_string(&cmd).unwrap()).unwrap();
        let redacted = round_trip(&cmd);
        let o = inner(&original);
        let r = inner(&redacted);

        // preserve — verbatim equality
        assert_eq!(o["idea_id"], r["idea_id"]);
        assert_eq!(o["workflow_id"], r["workflow_id"]);
        assert_eq!(o["workflow_title"], r["workflow_title"]);
        assert_eq!(o["workspace_root"], r["workspace_root"]);
        assert_eq!(o["artifact_root"], r["artifact_root"]);
        assert_eq!(o["workflow_yaml_path"], r["workflow_yaml_path"]);
        assert_eq!(o["agent_catalog_yaml_path"], r["agent_catalog_yaml_path"]);
    }

    #[test]
    fn test_redact_start_run_without_delivery_config_preserves_null() {
        // When delivery_configuration_json is genuinely absent (null),
        // audit should be able to distinguish "absent" from "redacted".
        let cmd = sample_start_run(false);
        let v = round_trip(&cmd);
        let inner = inner(&v);
        assert!(
            inner["delivery_configuration_json"].is_null(),
            "null delivery_configuration_json must stay null, not become [REDACTED]"
        );
    }

    // ── ApproveStage ─────────────────────────────────────────────────

    #[test]
    fn test_redact_approve_stage_redacts_comment() {
        let cmd = Command::ApproveStage(ApproveStageCmd {
            run_id: RunId::new(),
            stage_id: "state_6".into(),
            comment: Some("LGTM — customer incident INC-42 context".into()),
        });
        let v = round_trip(&cmd);
        let inner = inner(&v);
        assert_eq!(inner["comment"], Value::String(REDACTED.to_string()));
        let serialized = serde_json::to_string(&v).unwrap();
        assert!(!serialized.contains("INC-42"));
        assert!(!serialized.contains("customer incident"));
    }

    #[test]
    fn test_redact_approve_stage_preserves_run_and_stage_ids() {
        let run_id = RunId::new();
        let cmd = Command::ApproveStage(ApproveStageCmd {
            run_id,
            stage_id: "state_6".into(),
            comment: Some("anything".into()),
        });
        let v = round_trip(&cmd);
        let inner = inner(&v);
        assert_eq!(inner["run_id"], serde_json::json!(run_id));
        assert_eq!(inner["stage_id"], Value::String("state_6".into()));
    }

    // ── RejectStage ──────────────────────────────────────────────────

    #[test]
    fn test_redact_reject_stage_redacts_comment() {
        let cmd = Command::RejectStage(RejectStageCmd {
            run_id: RunId::new(),
            stage_id: "state_3".into(),
            comment: Some("Blocked: private API key sk-live-xyz in diff".into()),
        });
        let v = round_trip(&cmd);
        let inner = inner(&v);
        assert_eq!(inner["comment"], Value::String(REDACTED.to_string()));
        let serialized = serde_json::to_string(&v).unwrap();
        assert!(!serialized.contains("sk-live-xyz"));
    }

    #[test]
    fn test_redact_reject_stage_preserves_run_and_stage_ids() {
        let run_id = RunId::new();
        let cmd = Command::RejectStage(RejectStageCmd {
            run_id,
            stage_id: "state_4".into(),
            comment: None,
        });
        let v = round_trip(&cmd);
        let inner = inner(&v);
        assert_eq!(inner["run_id"], serde_json::json!(run_id));
        assert_eq!(inner["stage_id"], Value::String("state_4".into()));
    }

    // ── RetryStage ────────────────────────────────────────────────────
    //    P065: operator_instruction is redacted; all other fields preserved.

    #[test]
    fn test_redact_retry_stage_preserves_structural_fields_without_instruction() {
        let run_id = RunId::new();
        let cmd = Command::RetryStage(RetryStageCmd {
            run_id,
            stage_id: "state_7".into(),
            consume_quota_budget_now: true,
            agent_execution_id: None,
            legacy_discovery_override_policy: None,
            legacy_discovery_override_reason: None,
            operator_instruction: None,
            request_id: None,
        });
        let original: Value = serde_json::from_str(&serde_json::to_string(&cmd).unwrap()).unwrap();
        let redacted = round_trip(&cmd);
        assert_eq!(
            original, redacted,
            "RetryStage without instruction must be preserved field-for-field"
        );
    }

    #[test]
    fn test_redact_retry_stage_redacts_operator_instruction() {
        let run_id = RunId::new();
        let cmd = Command::RetryStage(RetryStageCmd {
            run_id,
            stage_id: "state_7".into(),
            consume_quota_budget_now: false,
            agent_execution_id: None,
            legacy_discovery_override_policy: None,
            legacy_discovery_override_reason: None,
            operator_instruction: Some("Focus only on the GraphQL scheduler slice".into()),
            request_id: None,
        });
        let v = round_trip(&cmd);
        let inner = inner(&v);
        assert_eq!(
            inner["operator_instruction"],
            Value::String(REDACTED.to_string()),
            "operator_instruction must be replaced by [REDACTED]"
        );
        let serialized = serde_json::to_string(&v).unwrap();
        assert!(!serialized.contains("GraphQL scheduler slice"));
        // structural fields still preserved
        assert_eq!(inner["run_id"], serde_json::json!(run_id));
        assert_eq!(inner["stage_id"], Value::String("state_7".into()));
    }

    #[test]
    fn test_redact_catalog_snapshot_retrofit_preserves_guard_fields() {
        let run_id = RunId::new();
        let cmd = Command::RetrofitCatalogSnapshot(RetrofitCatalogSnapshotCmd {
            run_id,
            expected_catalog_snapshot_hash: "a".repeat(64),
            reason: "operator-approved emergency retrofit".into(),
            scope: Default::default(),
        });
        let original: Value = serde_json::from_str(&serde_json::to_string(&cmd).unwrap()).unwrap();
        let redacted = round_trip(&cmd);
        assert_eq!(
            original, redacted,
            "RetrofitCatalogSnapshot audit payload must preserve hash guard and reason"
        );
    }

    #[test]
    fn test_redact_resume_escalation_deadline_redacts_reason_and_preserves_identity() {
        let run_id = RunId::new();
        let idempotency_key = uuid::Uuid::now_v7().to_string();
        let cmd = Command::ResumeEscalationDeadline(ResumeEscalationDeadlineCmd {
            run_id,
            escalation_ledger_id: "ledger-p058".into(),
            reason: "contains operator-only incident context".into(),
            idempotency_key: idempotency_key.clone(),
        });
        let value = round_trip(&cmd);
        let payload = inner(&value);

        assert_eq!(payload["run_id"], serde_json::json!(run_id));
        assert_eq!(payload["escalation_ledger_id"], "ledger-p058");
        assert_eq!(payload["idempotency_key"], idempotency_key);
        assert_eq!(payload["reason"], REDACTED);
        assert!(!value.to_string().contains("incident context"));
    }

    #[test]
    fn test_redact_resume_escalation_chain_redacts_reason_and_preserves_tier() {
        let run_id = RunId::new();
        let idempotency_key = uuid::Uuid::now_v7().to_string();
        let cmd = Command::ResumeEscalationChain(ResumeEscalationChainCmd {
            run_id,
            escalation_ledger_id: "ledger-p058".into(),
            target_tier_id: "claude_writer_fallback".into(),
            reason: "contains operator-only incident context".into(),
            operator_instruction: Some("repair only the rejected rollout contract fields".into()),
            idempotency_key: idempotency_key.clone(),
        });
        let value = round_trip(&cmd);
        let payload = inner(&value);

        assert_eq!(payload["run_id"], serde_json::json!(run_id));
        assert_eq!(payload["escalation_ledger_id"], "ledger-p058");
        assert_eq!(payload["target_tier_id"], "claude_writer_fallback");
        assert_eq!(payload["idempotency_key"], idempotency_key);
        assert_eq!(payload["reason"], REDACTED);
        assert_eq!(payload["operator_instruction"], REDACTED);
        assert!(!value.to_string().contains("incident context"));
        assert!(!value
            .to_string()
            .contains("rejected rollout contract fields"));
    }

    #[test]
    fn test_redact_workflow_conflict_resolution_redacts_operator_instruction() {
        let run_id = RunId::new();
        let cmd =
            Command::ResolveWorkflowConflictTransition(ResolveWorkflowConflictTransitionCmd {
                run_id,
                conflict_id: "conflict-1".into(),
                selected_transition_id: "review__to__refine__0".into(),
                resolution_reason: "operator selected one extra refine".into(),
                operator_instruction: Some("Focus only on the P041 CLI rendering blocker".into()),
                loop_budget_extension: None,
            });

        let v = round_trip(&cmd);
        let inner = inner(&v);
        assert_eq!(
            inner["operator_instruction"],
            Value::String(REDACTED.to_string()),
            "workflow conflict operator_instruction must be redacted"
        );
        let serialized = serde_json::to_string(&v).unwrap();
        assert!(!serialized.contains("P041 CLI rendering blocker"));
        assert_eq!(inner["run_id"], serde_json::json!(run_id));
        assert_eq!(inner["conflict_id"], Value::String("conflict-1".into()));
        assert_eq!(
            inner["selected_transition_id"],
            Value::String("review__to__refine__0".into())
        );
    }

    // ── CancelRun / ResetSession / RunStewardAnalysis ────────────────
    //    (preserve-all variants)

    #[test]
    fn test_redact_cancel_run_preserves_run_id() {
        let run_id = RunId::new();
        let cmd = Command::CancelRun(CancelRunCmd {
            run_id,
            request_id: None,
        });
        let original: Value = serde_json::from_str(&serde_json::to_string(&cmd).unwrap()).unwrap();
        let redacted = round_trip(&cmd);
        assert_eq!(original, redacted);
        let inner = inner(&redacted);
        assert_eq!(inner["run_id"], serde_json::json!(run_id));
    }

    #[test]
    fn test_redact_reset_session_preserves_all_fields() {
        let run_id = RunId::new();
        let cmd = Command::ResetSession(ResetSessionCmd {
            run_id,
            stage_id: "state_5".into(),
        });
        let original: Value = serde_json::from_str(&serde_json::to_string(&cmd).unwrap()).unwrap();
        let redacted = round_trip(&cmd);
        assert_eq!(
            original, redacted,
            "ResetSession must be preserved field-for-field"
        );
    }

    #[test]
    fn test_redact_run_steward_analysis_preserves_reason_and_artifact_base() {
        let cmd = Command::RunStewardAnalysis(RunStewardAnalysisCmd {
            reason: "post_run_hook".into(),
            artifact_base: Some("artifacts/steward/run-1".into()),
        });
        let v = round_trip(&cmd);
        let inner = inner(&v);
        assert_eq!(inner["reason"], Value::String("post_run_hook".into()));
        assert_eq!(
            inner["artifact_base"],
            Value::String("artifacts/steward/run-1".into())
        );
    }

    // Keep the journal oracle independent of the production field policy.
    #[test]
    fn test_redaction_matrix_covers_all_command_variants() {
        use domain::commands::{
            CreateIdeaCmd, ForceReconcileSideEffectCmd, MarkProviderSessionProcessAbsentCmd,
            OverrideArtifactContractCmd, P083RollbackExecutionCmd, P083SetEnforcementModeCmd,
            ProposalGateSettlementAction, RetryRunCmd, SettleProposalGateCmd,
            ShutdownProviderSessionCmd,
        };

        let run_id = RunId::new();
        let request_id = uuid::Uuid::new_v4().to_string();
        let samples: Vec<Command> = vec![
            Command::CreateIdea(CreateIdeaCmd {
                title: "Keep title".into(),
                body: "Keep complete operator idea".into(),
                workspace_root_path: Some("/workspace".into()),
                project_key: Some("PROJECT".into()),
            }),
            Command::RetryRun(RetryRunCmd {
                run_id,
                request_id: request_id.clone(),
            }),
            Command::OverrideArtifactContract(OverrideArtifactContractCmd {
                run_id,
                contract_id: "audit_report_v1".into(),
                override_type: "implementation_status".into(),
                from_status: "needs_code_fixes".into(),
                to_status: "implemented".into(),
                reason: "Keep override justification".into(),
                source_artifacts: vec!["artifact-1".into()],
                expires_at_stage: "manual_release".into(),
            }),
            Command::ResumeEscalationDeadline(ResumeEscalationDeadlineCmd {
                run_id,
                escalation_ledger_id: "ledger-deadline".into(),
                reason: "private deadline reason".into(),
                idempotency_key: uuid::Uuid::now_v7().to_string(),
            }),
            Command::ResumeEscalationChain(ResumeEscalationChainCmd {
                run_id,
                escalation_ledger_id: "ledger-chain".into(),
                target_tier_id: "tier-2".into(),
                reason: "private chain reason".into(),
                operator_instruction: Some("private chain instruction".into()),
                idempotency_key: uuid::Uuid::now_v7().to_string(),
            }),
            Command::SettleProposalGate(SettleProposalGateCmd {
                run_id,
                proposal_id: "P077".into(),
                stage_id: "gate".into(),
                action: ProposalGateSettlementAction::ImportReceipt,
                principal: "operator".into(),
                capability: "settle".into(),
                journal_id: "journal-1".into(),
                authority: "gate-executor".into(),
                reason: "private gate reason".into(),
                source_artifacts: vec!["artifact-2".into()],
                workflow_digest: "workflow-hash".into(),
                worktree_head: "main".into(),
                dirty_or_changed_file_digest: "files-hash".into(),
                source_generation_ids: vec!["generation-2".into()],
                current_fingerprint: "fingerprint".into(),
                timeout_ms: Some(500),
                receipt_json: Some(r#"{"evidence":"private receipt"}"#.into()),
                accepted_risks: vec![],
            }),
            Command::ShutdownProviderSession(ShutdownProviderSessionCmd {
                provider_session_id: "session-shutdown".into(),
                request_id: request_id.clone(),
                reason: "private shutdown reason".into(),
            }),
            Command::P083RollbackExecution(P083RollbackExecutionCmd {
                request_id: request_id.clone(),
                target_enforcement_mode: "permissive".into(),
                reason: "private rollback reason".into(),
            }),
            Command::P083SetEnforcementMode(P083SetEnforcementModeCmd {
                request_id: request_id.clone(),
                target_mode: "enforce".into(),
                reason: "private enforcement reason".into(),
            }),
            Command::ForceReconcileSideEffect(ForceReconcileSideEffectCmd {
                effect_id: "effect-1".into(),
                request_id: request_id.clone(),
                decision_json: r#"{"note":"private reconciliation evidence"}"#.into(),
            }),
            Command::MarkProviderSessionProcessAbsent(MarkProviderSessionProcessAbsentCmd {
                provider_session_id: "session-absent".into(),
                cancellation_epoch: 7,
                request_id,
            }),
            sample_start_run(true),
            sample_start_run(false),
            Command::ApproveStage(ApproveStageCmd {
                run_id: RunId::new(),
                stage_id: "s".into(),
                comment: Some("x".into()),
            }),
            Command::ApproveStage(ApproveStageCmd {
                run_id: RunId::new(),
                stage_id: "s".into(),
                comment: None,
            }),
            Command::RejectStage(RejectStageCmd {
                run_id: RunId::new(),
                stage_id: "s".into(),
                comment: Some("x".into()),
            }),
            Command::RejectStage(RejectStageCmd {
                run_id: RunId::new(),
                stage_id: "s".into(),
                comment: None,
            }),
            Command::RetryStage(RetryStageCmd {
                run_id: RunId::new(),
                stage_id: "s".into(),
                consume_quota_budget_now: false,
                agent_execution_id: None,
                legacy_discovery_override_policy: None,
                legacy_discovery_override_reason: None,
                operator_instruction: None,
                request_id: None,
            }),
            Command::RetryStage(RetryStageCmd {
                run_id: RunId::new(),
                stage_id: "s".into(),
                consume_quota_budget_now: false,
                agent_execution_id: None,
                legacy_discovery_override_policy: None,
                legacy_discovery_override_reason: None,
                operator_instruction: Some("Focus on X".into()),
                request_id: None,
            }),
            Command::ConsumeProviderQuotaHold(ConsumeProviderQuotaHoldCmd {
                run_id: RunId::new(),
                stage_id: "s".into(),
                reason: "operator confirmed cooldown elapsed".into(),
            }),
            Command::ResolveWorkflowConflictTransition(ResolveWorkflowConflictTransitionCmd {
                run_id: RunId::new(),
                conflict_id: "conflict-1".into(),
                selected_transition_id: "review__to__refine__0".into(),
                resolution_reason: "operator selected loop-budget continuation".into(),
                operator_instruction: Some("Focus on the requested blocker only".into()),
                loop_budget_extension: None,
            }),
            Command::ExtendWorkflowLoopBudget(ExtendWorkflowLoopBudgetCmd {
                run_id: RunId::new(),
                extension: WorkflowLoopBudgetExtensionCmd {
                    counter: "implementation_revision_cycles".into(),
                    additional_cycles: 20,
                    reason: "operator granted more refinement cycles".into(),
                    target_conflict_id: Some("conflict-1".into()),
                },
            }),
            Command::OverrideLegacyDiscoveryPolicy(OverrideLegacyDiscoveryPolicyCmd {
                run_id: RunId::new(),
                stage_id: "s".into(),
                target_stage_execution_id: StageExecutionId::new(),
                target_attempt_number: 2,
                legacy_discovery_override_policy: LegacyBroadDiscoveryPolicy::WorkflowOptIn,
                legacy_discovery_override_reason: "operator override".into(),
            }),
            Command::MainSyncRequest(MainSyncRequestCmd {
                run_id: RunId::new(),
                trigger_reason: MainSyncTriggerReason::BeforeReview,
                idempotency_key: "run-1:before-review".into(),
                requested_by_stage_id: Some("state_8".into()),
                requested_by_work_item_id: Some("work-item-1".into()),
            }),
            Command::MainSyncRetry(MainSyncRetryCmd {
                run_id: RunId::new(),
                idempotency_key: "run-1:retry".into(),
                failed_attempt_id: Some("attempt-1".into()),
                reason: Some("operator retry".into()),
            }),
            Command::MainSyncSetRunOverride(MainSyncSetRunOverrideCmd {
                run_id: RunId::new(),
                mode: MainSyncMode::ManualOnly,
                reason: "freeze automatic sync".into(),
            }),
            Command::MainSyncRepairState(MainSyncRepairStateCmd {
                run_id: RunId::new(),
                attempt_id: Some("attempt-1".into()),
                recovery_note: Some("repair barrier lease".into()),
            }),
            Command::MainSyncRecordRecoveryDecision(MainSyncRecordRecoveryDecisionCmd {
                run_id: RunId::new(),
                decision: MainSyncRecoveryDecision::RetrySync,
                summary: "retry after repair".into(),
            }),
            Command::KnowledgeCapsuleIgnore(KnowledgeCapsuleIgnoreCmd {
                run_id: RunId::new(),
                capsule_id: "capsule-1".into(),
                reason: "irrelevant to current subsystem".into(),
            }),
            Command::CancelRun(CancelRunCmd {
                run_id: RunId::new(),
                request_id: None,
            }),
            Command::ResetSession(ResetSessionCmd {
                run_id: RunId::new(),
                stage_id: "s".into(),
            }),
            Command::RunStewardAnalysis(RunStewardAnalysisCmd {
                reason: "manual".into(),
                artifact_base: None,
            }),
            Command::ResolveLeadMediationConfirmation(ResolveLeadMediationConfirmationCmd {
                run_id: RunId::new(),
                mediation_record_id: "med-1".into(),
                confirmation_subject_id: "conf-1".into(),
                decision: MediationConfirmationDecision::Confirm,
                comment: Some("Looks good".into()),
                conflict_fingerprint: "sha256:abc".into(),
                idempotency_key: "idem-1".into(),
            }),
            Command::ResolveApproval(ResolveApprovalCmd {
                approval_id: domain::ids::ApprovalId::new(),
                decision: ApprovalResolutionDecision::Approved,
                rationale: Some("LGTM".into()),
                run_id: RunId::new(),
                stage_id: "state_6".into(),
                idempotency_key: None,
                request_id: None,
            }),
            Command::ResolveApproval(ResolveApprovalCmd {
                approval_id: domain::ids::ApprovalId::new(),
                decision: ApprovalResolutionDecision::Rejected,
                rationale: Some("Needs rework".into()),
                run_id: RunId::new(),
                stage_id: "state_3".into(),
                idempotency_key: None,
                request_id: None,
            }),
            Command::RetrofitCatalogSnapshot(RetrofitCatalogSnapshotCmd {
                run_id: RunId::new(),
                expected_catalog_snapshot_hash: "b".repeat(64),
                reason: "operator-approved emergency retrofit".into(),
                scope: Default::default(),
            }),
        ];

        let mut seen = std::collections::HashSet::new();
        for cmd in &samples {
            let raw = serde_json::to_string(cmd).expect("serialize");
            let redacted = redact_for_journal(cmd, &raw);
            let actual: Value = serde_json::from_str(&redacted)
                .expect("redacted output must be valid JSON for every variant");

            let private_fields: &[&str] = match cmd {
                Command::StartRun(_) => &["delivery_configuration_json"],
                Command::ApproveStage(_)
                | Command::RejectStage(_)
                | Command::ResolveLeadMediationConfirmation(_) => &["comment"],
                Command::RetryStage(_) | Command::ResolveWorkflowConflictTransition(_) => {
                    &["operator_instruction"]
                }
                Command::ResumeEscalationDeadline(_)
                | Command::ShutdownProviderSession(_)
                | Command::P083RollbackExecution(_)
                | Command::P083SetEnforcementMode(_) => &["reason"],
                Command::ResumeEscalationChain(_) => &["reason", "operator_instruction"],
                Command::ResolveApproval(_) => &["rationale"],
                Command::SettleProposalGate(_) => &["reason", "receipt_json"],
                Command::ForceReconcileSideEffect(_) => &["decision_json"],
                Command::CreateIdea(_)
                | Command::ConsumeProviderQuotaHold(_)
                | Command::ExtendWorkflowLoopBudget(_)
                | Command::OverrideLegacyDiscoveryPolicy(_)
                | Command::MainSyncRequest(_)
                | Command::MainSyncRetry(_)
                | Command::MainSyncSetRunOverride(_)
                | Command::MainSyncRepairState(_)
                | Command::MainSyncRecordRecoveryDecision(_)
                | Command::KnowledgeCapsuleIgnore(_)
                | Command::RetrofitCatalogSnapshot(_)
                | Command::CancelRun(_)
                | Command::RetryRun(_)
                | Command::ResetSession(_)
                | Command::RunStewardAnalysis(_)
                | Command::OverrideArtifactContract(_)
                | Command::MarkProviderSessionProcessAbsent(_) => &[],
            };
            let mut expected = serde_json::to_value(cmd).unwrap();
            let (variant, payload) = expected.as_object_mut().unwrap().iter_mut().next().unwrap();
            seen.insert(variant.clone());
            for &field in private_fields {
                if !payload[field].is_null() {
                    payload[field] = serde_json::json!("[REDACTED]");
                }
            }
            assert_eq!(
                actual, expected,
                "only sensitive fields may change for {cmd:?}"
            );
        }
        assert_eq!(
            seen.len(),
            31,
            "each command variant needs a runtime sample"
        );
    }
}
