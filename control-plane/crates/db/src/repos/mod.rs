pub mod agent_execution_discovery_diagnostics;
pub mod agent_execution_runtime_facts;
pub mod agent_execution_runtime_receipts;
pub mod agent_executions;
pub mod agent_retry_budget_ledger;
pub mod agent_work_continuations;
pub mod approval_mutation_idempotency;
pub mod approvals;
pub mod artifact_contracts;
pub mod artifacts;
pub mod audit_log;
pub mod cancel_late_output_overflow;
pub mod closeout;
pub mod code_writer_completion_receipts;
pub mod command_idempotency;
pub mod command_journal;
pub mod dynamic_materialization;
pub mod escalation;
pub mod evidence_spool_refs;
pub mod hot_read_circuit;
pub mod human_files;
pub mod human_presentations;
pub mod ideas;
pub mod lead_conflict_mediations;
pub mod lead_mediation_confirmations;
pub mod legacy_discovery_overrides;
pub mod maintenance;
pub mod mcp_command_idempotency;
pub mod native_release_evidence;
pub mod native_release_sources;
pub mod output_contract_repair;
pub mod p077_rollout;
pub mod p080;
pub mod p082_recovery_matrix;
pub mod p086_resurrection_raw_receipts;
pub mod projection_invalidation;
pub mod projections;
pub mod provider_sessions;
pub mod retry_operator_instructions;
pub mod retry_payload_recovery_events;
pub mod retry_stage_execution_authorities;
pub mod review_context;
pub mod review_context_admission;
pub mod p114_rollout;
pub mod rollout_contract_checks;
pub mod routing_receipts;
pub mod run_continuation_approvals;
pub mod run_continuation_commands;
pub mod run_continuation_inputs;
pub mod run_continuation_witness;
pub mod run_continuations;
pub mod runs;
pub mod scheduler;
pub mod sessions;
pub mod shutdown_receipts;
pub mod side_effects;
pub mod stages;
pub mod startup_repairs;
pub mod steward;
pub mod storage_health;
pub mod system_executions;
pub mod toolchain_cache_housekeeping;
pub mod validation;
pub mod work_items;
pub mod workflow_conflicts;
pub mod workflow_outputs;
pub mod xcode_effect_attempts;

type WriteQuery<'q> = sqlx::query::Query<'q, sqlx::Postgres, sqlx::postgres::PgArguments>;

// These repositories treat schema/type disagreement as an invariant violation.
fn decode_row<T>(row: sqlx::postgres::PgRow) -> T
where
    for<'r> T: sqlx::FromRow<'r, sqlx::postgres::PgRow>,
{
    T::from_row(&row).unwrap()
}

pub mod review_source_access;

pub mod execution_source_scopes;
