use super::{Codec, Record, Select, Write, WriteCodec};

pub fn records() -> Vec<Record> {
    vec![
        Record {
            owned: true,
            try_get: true,
            relaxed_dates: true,
            flat_dates: true,
            writes: vec![Write::insert(
                "insert_escalation_deadline_window_query",
                "escalation_deadline_windows",
            )],
            ..Record::new(
                "../domain/src/escalation.rs",
                "EscalationDeadlineWindow",
                "escalation",
                "parse_deadline_window_row",
                "23ff23a6266772ada5b1ef3726e541fa8fd4a18ddc4fcf24a0894a34ae2632a6",
            )
        },
        Record {
            owned: true,
            try_get: true,
            relaxed_dates: true,
            flat_dates: true,
            flat_ids: true,
            writes: vec![
                Write::insert("insert_escalation_ledger_query", "escalation_ledger"),
                Write {
                    verb: "INSERT OR IGNORE",
                    ..Write::insert("insert_escalation_ledger_query_2", "escalation_ledger")
                },
            ],
            ..Record::new(
                "../domain/src/escalation.rs",
                "EscalationLedger",
                "escalation",
                "read_ledger_row",
                "992c4c22862351ef4d34229bd492b2cf44463673647f10f63c016c03db7d137a",
            )
        },
        Record {
            owned: true,
            try_get: true,
            relaxed_dates: true,
            flat_dates: true,
            flat_ids: true,
            ..Record::new(
                "../domain/src/escalation.rs",
                "EscalationExecutionMetadata",
                "escalation",
                "read_execution_metadata_row",
                "7ae54b527ebfba0287433c79cabdda343a1f63ebbb2cfd60ba65b22d36ddd423",
            )
        },
        Record {
            mapper: None,
            flat_dates: true,
            flat_ids: true,
            writes: vec![Write {
                verb: "INSERT OR IGNORE",
                ..Write::insert(
                    "insert_dynamic_materialization_record_query",
                    "dynamic_materialization_records",
                )
            }],
            ..Record::new(
                "../domain/src/routing.rs",
                "DynamicMaterializationRecord",
                "dynamic_materialization",
                "parse_row",
                "74e2ad32da54d52730722c2495ffe3bd8c3085943281525b1ffe5cd25619b1f8",
            )
        },
        Record {
            codecs: &[
                ("repaired", Codec::BoolInteger),
                ("current_json", Codec::Json),
                ("provenance_json", Codec::Json),
                ("repaired_fields_json", Codec::Json),
                ("diagnostic_json", Codec::Json),
            ],
            ..Record::new(
                "../domain/src/retry_authority.rs",
                "RetryPayloadRecoveryEvent",
                "retry_payload_recovery_events",
                "parse_row",
                "c93e8f44ef20cbc9903e66488d426fab2da10a1962794a40a5055c2e3374f5ba",
            )
        },
        Record {
            owned: true,
            codecs: &[("payload_json", Codec::Json)],
            ..Record::new(
                "src/repos/storage_health.rs",
                "StorageWritePressureSnapshot",
                "storage_health",
                "parse_snapshot_row",
                "268c7a5c17a5ec8a4932aefbd5f93c41a63ba9f32efc297feb8ca0ca5aced3a5",
            )
        },
        Record {
            mapper: None,
            flat_dates: true,
            flat_ids: true,
            parse_types: &["SystemExecutionStatus"],
            writes: vec![Write::insert(
                "insert_system_execution_query",
                "system_executions",
            )],
            ..Record::new(
                "../domain/src/routing.rs",
                "SystemExecution",
                "system_executions",
                "parse_row",
                "c11126ec661d9a17f6d5e6e4d846fac21ce1caf6cb4b5bf765e63409ae2033ab",
            )
        },
        Record {
            owned: true,
            codecs: &[
                (
                    "last_sweep_started_at",
                    Codec::BorrowedHelper("parse_datetime"),
                ),
                ("created_at", Codec::BorrowedHelper("parse_datetime")),
            ],
            writes: vec![Write::insert(
                "insert_toolchain_cache_housekeeping_readback_query",
                "toolchain_cache_housekeeping_readbacks",
            )],
            ..Record::new(
                "src/repos/toolchain_cache_housekeeping.rs",
                "ToolchainCacheHousekeepingReadback",
                "toolchain_cache_housekeeping",
                "parse_row",
                "50dd906d8f0e79990615438bd5786e1311b9cca84f05862fe4056afb6081beec",
            )
        },
        Record {
            owned: true,
            parse_types: &["ApprovalDecision"],
            ..Record::new(
                "../domain/src/approval.rs",
                "Approval",
                "approvals",
                "parse_approval_row",
                "0f67490124c0019a3d573898f918244bc21eb64472a9daedad4c4fc431430cb7",
            )
        },
        Record {
            infallible: true,
            codecs: &[(
                "resurrection_phase",
                Codec::ValueHelper("decode_resurrection_phase"),
            )],
            ..Record::new(
                "../domain/src/continuation.rs",
                "ContinuationRecord",
                "agent_work_continuations",
                "row_to_record",
                "931035e2958c33510998ce4af27c3c57dfe2f7e5273e50b4110be89b5a1f3539",
            )
        },
        Record {
            infallible: true,
            codecs: &[("labels_json", Codec::ValueHelper("decode_metric_labels"))],
            ..Record::new(
                "src/repos/agent_work_continuations.rs",
                "P086ContinuationMetricEvent",
                "agent_work_continuations",
                "row_to_metric_event",
                "601cb5a605b029eb7a512c70826b4668104a4b8a46fd37b97cf610555d9a8e1f",
            )
        },
        Record {
            owned: true,
            try_get: true,
            codecs: &[
                ("kind", Codec::Helper("decode_evidence_kind")),
                ("status", Codec::Helper("decode_evidence_status")),
            ],
            ..Record::new(
                "src/repos/evidence_spool_refs.rs",
                "EvidenceSpoolRef",
                "evidence_spool_refs",
                "parse_row",
                "f88c6e4d8ecc106a2cee5a1181d49d37707da422017057f121967ea575d95326",
            )
        },
        Record {
            parse_types: &["RetryAuthorityEntryKind", "RetryAuthorityState"],
            writes: vec![Write::insert(
                "insert_retry_stage_execution_authority_query",
                "retry_stage_execution_authorities",
            )],
            ..Record::new(
                "../domain/src/retry_authority.rs",
                "RetryStageExecutionAuthority",
                "retry_stage_execution_authorities",
                "parse_row",
                "84555e22209cc3dc3bef2ff7a47b52923590548a880c5ca2d872e3ec08495df4",
            )
        },
        Record {
            owned: true,
            parse_types: &["WorkItemKind", "WorkItemStatus"],
            ..Record::new(
                "src/work_item.rs",
                "WorkItem",
                "work_items",
                "parse_work_item_row",
                "ab697457868ce59899570a696727e10e61ea04ad6cfc2684e8c6ea4865217262",
            )
        },
        Record {
            parse_types: &["LeadMediationStatus"],
            writes: vec![Write::insert(
                "insert_lead_conflict_mediation_record_query",
                "lead_conflict_mediations",
            )],
            ..Record::new(
                "../domain/src/mediation.rs",
                "LeadConflictMediationRecord",
                "lead_conflict_mediations",
                "parse_row",
                "b04f62511e2c7d7102ff8ea3c0e5232a3863cb4ce15f4d0dcaf3800182b4b493",
            )
        },
        Record {
            owned: true,
            codecs: &[(
                "status",
                Codec::BorrowedHelper("session_generation_status_from_str"),
            )],
            writes: vec![Write {
                enum_helper: Some("session_generation_status_to_str"),
                ..Write::insert("insert_session_generation_query", "session_generations")
            }],
            select: Some(Select::Macro(
                "select_session_generations",
                "session_generations",
            )),
            ..Record::new(
                "../domain/src/session.rs",
                "SessionGeneration",
                "sessions",
                "parse_generation_row",
                "61e405b93cae2f4bf6c0488aa9184684dda162458f7f537a0948cfeec36da0e8",
            )
        },
        Record {
            owned: true,
            writes: vec![Write::insert(
                "insert_session_lineage_query",
                "session_lineages",
            )],
            ..Record::new(
                "../domain/src/session.rs",
                "SessionLineage",
                "sessions",
                "parse_lineage_row",
                "dc91f1bd7a0d5b4ff7c540b46f46a6a7f51731a917148e3d3c1258d54b2c297f",
            )
        },
        Record {
            owned: true,
            codecs: &[(
                "event_type",
                Codec::BorrowedHelper("session_event_type_from_str"),
            )],
            writes: vec![Write {
                enum_helper: Some("session_event_type_to_str"),
                ..Write::insert("insert_session_event_query", "session_events")
            }],
            ..Record::new(
                "../domain/src/session.rs",
                "SessionEvent",
                "sessions",
                "parse_event_row",
                "f765fe67fe934a7cee82a090ca13c761cead1f26773fa724a640c7ba77939551",
            )
        },
        Record {
            flat_ids: true,
            codecs: &[(
                "provider_family",
                Codec::ValueHelper("decode_provider_family"),
            )],
            ..Record::new(
                "src/repos/agent_executions.rs",
                "RunningAgentExecution",
                "agent_executions",
                "parse_running_agent_execution_row",
                "201b7c248dfcd9a127494763edf08cc1dea19d60b2f1a95160775ef99d92ea01",
            )
        },
        Record {
            relaxed_dates: true,
            flat_ids: true,
            parse_types: &["AgentStatus"],
            codecs: &[
                (
                    "actual_toolchain_mapping_diagnostics_json",
                    Codec::MissingNone,
                ),
                ("escalation_policy_id", Codec::MissingNone),
                ("escalation_policy_hash", Codec::MissingNone),
                ("escalation_tier_id", Codec::MissingNone),
                ("escalation_tier_kind_raw", Codec::MissingNone),
                ("escalation_trigger_raw", Codec::MissingNone),
                ("escalation_digest_version", Codec::MissingNone),
                ("escalation_ledger_id", Codec::MissingNone),
            ],
            ..Record::new(
                "../domain/src/agent.rs",
                "AgentExecution",
                "agent_executions",
                "parse_agent_execution_row",
                "6730385c6411919b5fad8a58ce954d1027baafbec76e459e71fc312294fc6e6c",
            )
        },
        Record {
            parse_types: &[
                "RolloutContractStatus",
                "RolloutContractDecision",
                "RolloutContractLifecycleState",
                "RolloutContractEnforcementMode",
                "ProjectionIntegrity",
            ],
            codecs: &[
                ("failure_reasons", Codec::JsonColumn("failure_reasons_json")),
                ("diagnostics", Codec::JsonColumn("diagnostics_json")),
                ("waiver", Codec::JsonColumn("waiver_json")),
                ("rollback_disposition", Codec::LegacyRollback),
            ],
            ..Record::new(
                "src/repos/rollout_contract_checks.rs",
                "StoredRolloutContractCheck",
                "rollout_contract_checks",
                "parse_row",
                "78ea4f6f32dda7f80ec71527306eddbefae15e9a2c76617a966bb223aa2c1bbe",
            )
        },
        Record {
            codecs: &[("labels_json", Codec::Json)],
            ..Record::new(
                "src/repos/rollout_contract_checks.rs",
                "RolloutContractMetricEvent",
                "rollout_contract_checks",
                "parse_metric_event_row",
                "4a987bcb0cbaca60e79e3c146e513f2ed6bfedffcb37a723edd0e84e3c92112c",
            )
        },
        Record {
            parse_types: &["MediationConfirmationStatus"],
            writes: vec![Write::insert(
                "insert_lead_mediation_confirmation_query",
                "lead_mediation_confirmations",
            )],
            ..Record::new(
                "../domain/src/mediation.rs",
                "LeadMediationConfirmation",
                "lead_mediation_confirmations",
                "parse_row",
                "2663a543e0fbdb8afe9d90b8614efae37f2780236b8d06772d3221c7385d14f1",
            )
        },
        Record {
            flat_ids: true,
            codecs: &[("ledger_id", Codec::Column("id"))],
            ..Record::new(
                "src/repos/agent_retry_budget_ledger.rs",
                "ProviderFamilyQuotaWait",
                "agent_retry_budget_ledger",
                "parse_provider_family_quota_wait_row",
                "0fc272e13961a4da185f18775db8b2c699ab1fd632cf13fe9d45e6f7b5270007",
            )
        },
        Record {
            flat_ids: true,
            ..Record::new(
                "src/repos/agent_retry_budget_ledger.rs",
                "QuotaLedgerAutoRetryCandidate",
                "agent_retry_budget_ledger",
                "parse_auto_retry_candidate_row",
                "64e601159be201f2ed4ac9a19f8faf43566b92e575f08f0fa7591dd3bfdc5daa",
            )
        },
        Record {
            flat_ids: true,
            ..Record::new(
                "src/repos/agent_retry_budget_ledger.rs",
                "HistoricalQuotaResetCandidate",
                "agent_retry_budget_ledger",
                "parse_historical_quota_reset_candidate_row",
                "1ad80341b9ac0a301943389de68f4429c44e9a7e02ec99ec4108c04917dc64f4",
            )
        },
        Record {
            flat_ids: true,
            parse_types: &["OwnerKind"],
            codecs: &[
                (
                    "failure_kind",
                    Codec::ParseDefault("AgentFailureKind::Unknown"),
                ),
                ("normal_budget_consumed", Codec::BoolInteger),
            ],
            ..Record::new(
                "src/repos/agent_retry_budget_ledger.rs",
                "AgentRetryBudgetLedgerRow",
                "agent_retry_budget_ledger",
                "parse_row",
                "429650a5ffff9cde11fa2d153b5397c19166374cd48f666041af2ffb185ff5b7",
            )
        },
        Record {
            flat_ids: true,
            parse_types: &["RetryInstructionScopeKind"],
            ..Record::new(
                "../domain/src/retry_instruction.rs",
                "RetryOperatorInstructionBinding",
                "retry_operator_instructions",
                "parse_binding_row",
                "4a3e068065cde38f28ae146b55ee878be6043b0514635875c6bb20e960c6468d",
            )
        },
        Record {
            flat_ids: true,
            parse_types: &["RetryInstructionDeliveryStatus"],
            ..Record::new(
                "../domain/src/retry_instruction.rs",
                "RetryOperatorInstructionDelivery",
                "retry_operator_instructions",
                "parse_delivery_row",
                "bacbd8dff959116f992534fdedad00682cc6802eed0b261e71cfcfcaabe3327d",
            )
        },
        Record {
            owned: true,
            infallible: true,
            codecs: &[
                ("repair_budget_consumed", Codec::BoolInteger),
                ("fallback_budget_consumed", Codec::BoolInteger),
            ],
            writes: vec![Write {
                numbered: false,
                ..Write::insert(
                    "insert_output_contract_repair_event_row_query",
                    "output_contract_repair_events",
                )
            }],
            select: Some(Select::Macro(
                "select_output_contract_repair_events",
                "output_contract_repair_events",
            )),
            ..Record::new(
                "../domain/src/output_contract_repair.rs",
                "OutputContractRepairEventRow",
                "output_contract_repair",
                "map_event_row",
                "936b3f54ba33ff0ec60908b4d91f79bb2b34f81127e3afa8f105de4a629c0c5f",
            )
        },
        Record {
            owned: true,
            parse_types: &["LeaseState", "LeaseKind"],
            codecs: &[("lease_kind", Codec::ValueHelper("decode_lease_kind"))],
            writes: vec![Write {
                numbered: false,
                codecs: &[("lease_state", WriteCodec::Reserved)],
                ..Write::insert(
                    "insert_output_contract_repair_lease_row_query",
                    "output_contract_repair_leases",
                )
            }],
            ..Record::new(
                "../domain/src/output_contract_repair.rs",
                "OutputContractRepairLeaseRow",
                "output_contract_repair",
                "map_lease_row",
                "3a652984bb4eee399e327e2d7531223e62f8b91c40804aabe8c15d48a3904384",
            )
        },
        Record {
            flat_ids: true,
            codecs: &[
                ("requested_policy", Codec::BorrowedHelper("parse_policy")),
                ("from_policy", Codec::BorrowedHelper("parse_policy")),
                ("status", Codec::BorrowedHelper("parse_status")),
            ],
            ..Record::new(
                "../domain/src/discovery.rs",
                "LegacyDiscoveryOverride",
                "legacy_discovery_overrides",
                "parse_row",
                "158ff9b376161fced2b0a83aedcad58190875fdf6ff788f442354424310aaecd",
            )
        },
        Record {
            owned: true,
            writes: vec![Write {
                conflict: &["scope", "scope_id"],
                ..Write::insert(
                    "insert_scheduler_service_state_query",
                    "scheduler_service_state",
                )
            }],
            ..Record::new(
                "src/repos/scheduler.rs",
                "SchedulerServiceState",
                "scheduler",
                "parse_service_state_row",
                "67f09f4f4fd8ae5f4f7022326c20d69b046824abe84c0c739f914a15ae6d2df8",
            )
        },
        Record {
            owned: true,
            codecs: &[("provider_family", Codec::EmptyStringNone)],
            writes: vec![
                Write {
                    conflict: &["scope", "scope_id", "provider_family", "top_reason"],
                    codecs: &[("provider_family", WriteCodec::EmptyString)],
                    ..Write::insert(
                        "insert_scheduler_queue_summary_query",
                        "scheduler_queue_summaries",
                    )
                },
                Write {
                    codecs: &[("provider_family", WriteCodec::EmptyString)],
                    ..Write::insert(
                        "insert_scheduler_queue_summary_query_2",
                        "scheduler_queue_summaries",
                    )
                },
            ],
            ..Record::new(
                "src/repos/scheduler.rs",
                "SchedulerQueueSummary",
                "scheduler",
                "parse_queue_summary_row",
                "aa09bd147cb805a0c80c36e60ef43e7701ea8ebba85996fdaf8e133f77c4a921",
            )
        },
        Record {
            owned: true,
            writes: vec![Write::insert(
                "insert_scheduler_health_snapshot_query",
                "scheduler_health_snapshots",
            )],
            ..Record::new(
                "src/repos/scheduler.rs",
                "SchedulerHealthSnapshot",
                "scheduler",
                "parse_health_snapshot_row",
                "9df2139559ae4b5917e442dad81d96e73b81712928e602ba77fcc66e56df027f",
            )
        },
        Record {
            owned: true,
            writes: vec![Write::insert(
                "insert_host_interruption_epoch_query",
                "host_interruption_epochs",
            )],
            ..Record::new(
                "src/repos/scheduler.rs",
                "HostInterruptionEpoch",
                "scheduler",
                "parse_host_interruption_epoch_row",
                "b6746f1badc5f3e911e89dbaeefbda4bace0e00ce2440f9cc891e3284108a84b",
            )
        },
        Record {
            owned: true,
            writes: vec![Write::insert(
                "insert_host_interruption_affected_execution_query",
                "host_interruption_affected_executions",
            )],
            ..Record::new(
                "src/repos/scheduler.rs",
                "HostInterruptionAffectedExecution",
                "scheduler",
                "parse_host_interruption_affected_execution_row",
                "21a586c97b00180e5991df38994ad11a64cb331a870542c09a09b0ce1a2a76ff",
            )
        },
        Record {
            parse_types: &["ArtifactFormat"],
            codecs: &[("is_pinned", Codec::BoolInteger)],
            writes: vec![Write::insert("insert_artifact_query", "artifacts")],
            ..Record::new(
                "../domain/src/artifact.rs",
                "Artifact",
                "artifacts",
                "parse_artifact_row",
                "5874204a808a4465e7d1279e263642a70dae591c2dbd045d4a3bed4d3be79bb1",
            )
        },
        Record {
            parse_types: &["RunStatus"],
            writes: vec![Write::insert("insert_run_query", "runs")],
            select: Some(Select::Columns("SELECT_COLS")),
            ..Record::new(
                "../domain/src/run.rs",
                "Run",
                "runs",
                "parse_run_row",
                "3acb4ba8023fb69d40f4fb1f25910bebfb1343d0328537a8cd56200a8259c9a6",
            )
        },
        Record {
            codecs: &[("labels_json", Codec::Json)],
            ..Record::new(
                "src/repos/workflow_conflicts.rs",
                "WorkflowConflictMetricEvent",
                "workflow_conflicts",
                "decode_metric_event_row",
                "3d846f9cc46d7da8a16a823ed4d1e74eb189049e768f203126ee104c8f8d700c",
            )
        },
        Record {
            flat_ids: true,
            ..Record::new(
                "../domain/src/agent.rs",
                "AgentExecutionRuntimeReceiptRecord",
                "agent_execution_runtime_receipts",
                "parse_row",
                "5a484a124fb2bf62850fbe18ca2578a6f2e96683b659da9247a19abecef98971",
            )
        },
        Record {
            codecs: &[
                ("missing_outputs", Codec::Json),
                ("stale_outputs", Codec::Json),
            ],
            writes: vec![Write {
                conflict: &["agent_execution_id"],
                encoded: &["missing_outputs", "stale_outputs"],
                ..Write::insert(
                    "insert_code_writer_completion_receipt_record_query",
                    "code_writer_completion_receipts",
                )
            }],
            ..Record::new(
                "../domain/src/code_writer_completion.rs",
                "CodeWriterCompletionReceiptRecord",
                "code_writer_completion_receipts",
                "parse_receipt_row",
                "7e3e303843448aa6813876e3617e6770e8396d39f96f0ead1415d2b1fbe1967b",
            )
        },
        Record {
            writes: vec![Write::insert(
                "insert_code_writer_completion_text_capture_record_query",
                "code_writer_completion_text_captures",
            )],
            ..Record::new(
                "../domain/src/code_writer_completion.rs",
                "CodeWriterCompletionTextCaptureRecord",
                "code_writer_completion_receipts",
                "parse_text_capture_row",
                "4921c22e7176f5c6a04fee24292770cf595f946d261f1adb39d0b8416bb7e447",
            )
        },
        Record {
            writes: vec![Write::insert(
                "insert_code_writer_completion_output_decision_record_query",
                "code_writer_completion_output_decisions",
            )],
            ..Record::new(
                "../domain/src/code_writer_completion.rs",
                "CodeWriterCompletionOutputDecisionRecord",
                "code_writer_completion_receipts",
                "parse_output_decision_row",
                "ed71bc1391118b5f364575008954e7c84525725f4cfee6509c898fb6b17c18ae",
            )
        },
        Record {
            writes: vec![Write::insert(
                "insert_code_writer_output_settlement_row_query",
                "code_writer_output_settlement_rows",
            )],
            ..Record::new(
                "../domain/src/code_writer_completion.rs",
                "CodeWriterOutputSettlementRow",
                "code_writer_completion_receipts",
                "parse_settlement_row",
                "f0290cf7e330e496f254c4d5a5f0e67fa607a5d96aa8ce9f37da115271983401",
            )
        },
        Record {
            parse_types: &["CohortQuality", "StewardAnalysisStatus"],
            writes: vec![Write::insert(
                "insert_steward_analysis_query",
                "steward_analyses",
            )],
            ..Record::new(
                "../domain/src/steward.rs",
                "StewardAnalysis",
                "steward",
                "parse_analysis_row",
                "d4a6b24768f2f18875f471991e22bb0a8fb01fdb945eb97f411d4f0cf6fd2712",
            )
        },
        Record {
            writes: vec![Write::insert(
                "insert_steward_recommendation_query",
                "steward_recommendations",
            )],
            ..Record::new(
                "../domain/src/steward.rs",
                "StewardRecommendation",
                "steward",
                "parse_recommendation_row",
                "1273ae7de427120bde20cb93430f32a3812a3b29cc07d684d88170cad3bebbdb",
            )
        },
        Record {
            parse_types: &["StageStatus", "StageSettlementKind"],
            writes: vec![Write::insert(
                "insert_stage_execution_query",
                "stage_executions",
            )],
            ..Record::new(
                "../domain/src/stage.rs",
                "StageExecution",
                "stages",
                "parse_stage_row",
                "810f5fffa1e8a6f72e64a9cfb829378d2fe61b2713ed7cbbc89aa2ff8700e149",
            )
        },
        Record {
            owned: true,
            infallible: true,
            codecs: &[("projection_mutation_blocked", Codec::BoolInteger)],
            ..Record::new(
                "src/repos/cancel_late_output_overflow.rs",
                "CancelLateOutputOverflowRow",
                "cancel_late_output_overflow",
                "map_overflow_row",
                "d1e268dff7811c217ffff9dd38127c3aae198dc7e303eb22aaa70889a8da44a7",
            )
        },
        Record {
            owned: true,
            parse_types: &["IdeaStatus"],
            ..Record::new(
                "../domain/src/idea.rs",
                "Idea",
                "ideas",
                "parse_idea_row",
                "9e926ff98bcb9019cca02a07c062f1c85706481025424c42ec95f61af0ae11a1",
            )
        },
        Record {
            owned: true,
            codecs: &[
                ("source_generation_verified", Codec::BoolInteger),
                ("canonical_dimensions_json", Codec::Json),
            ],
            ..Record::new(
                "src/repos/artifact_contracts.rs",
                "ActiveArtifactContractGenerationRow",
                "artifact_contracts",
                "parse_active_generation_row",
                "04eb8c6bfecd30be36acc99067d03c2b2a3807f03a3129a5af3df37868e00e46",
            )
        },
        Record {
            owned: true,
            codecs: &[
                (
                    "source_artifacts",
                    Codec::JsonColumn("source_artifacts_json"),
                ),
                ("active", Codec::BoolInteger),
            ],
            ..Record::new(
                "../domain/src/artifact_contracts.rs",
                "ArtifactContractOverride",
                "artifact_contracts",
                "parse_override",
                "642f552417f7f3d5e9987222af7019f093d9cfa2ed145b24a9d29069aeeec120",
            )
        },
        Record {
            mapper: None,
            flat_dates: true,
            flat_ids: true,
            parse_types: &["RoutingReceiptStatus"],
            writes: vec![Write::insert(
                "insert_routing_receipt_query",
                "routing_receipts",
            )],
            ..Record::new(
                "../domain/src/routing.rs",
                "RoutingReceipt",
                "routing_receipts",
                "parse_row",
                "ffaab09c99f0a5da86fa82f92c6553c461ec1e027b959cbf2fd6f014c3f966fa",
            )
        },
    ]
}
