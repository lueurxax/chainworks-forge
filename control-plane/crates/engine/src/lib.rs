pub mod agent_mission_context;
pub mod cancellation;
pub mod capacity;
pub mod closeout_fingerprint;
pub mod closeout_loop_budget;
pub mod command_handler;
pub mod command_journal_redact;
pub mod contracts;
pub mod domain_engine;
pub mod event_bus;
pub mod evidence;
pub mod executor;
pub mod failure_classifier;
pub mod git_manifest;
pub mod host_interruption;
mod human_presentations;
pub mod housekeeping;
pub mod lifecycle_reporter;
pub mod main_sync_fixtures;
pub mod mcp;
pub mod mediation;
pub mod orchestrator;
pub mod orphaned_agents;
pub mod p058_deadline_resume;
#[cfg(test)]
pub mod parity_control;
pub mod preflight;
pub mod proposal_draft_repair;
pub mod proposal_process;
pub mod proposal_refinement;
pub mod proposal_semantic_checks;
pub mod proposal_review_router;
mod provider_health_fallback;
pub mod quality_gate_boundary;
pub mod recovery;
pub mod review_context_activation;
pub mod release;
pub mod p114_rollout;
pub mod p117_readback;
pub mod rollout_contract_preflight;
pub mod run_carry_forward;
pub mod session;
pub mod shadow_escalation;
pub mod shutdown_service;
pub mod side_effects;
mod stage_retry;
pub mod steward;
pub mod synthesizers;
pub mod work_queue;
mod workflow_records;
mod review_context_settlement;
mod review_source_check;
pub(crate) mod review_context_shadow;
pub mod worktree;
pub mod xcode_effect_admin;
pub mod xcode_effect_journal;

// boundary-no-op: shared record defaults are compiled only for tests.
#[cfg(test)]
#[path = "../../db/tests/fixtures/contract_import.rs"]
mod contract_import;
#[cfg(test)]
#[path = "../../domain/test-support/records.rs"]
mod test_records;

#[cfg(test)]
mod test_workflow;
pub(crate) mod review_context_handoff;

pub mod review_storage_activation;

pub mod execution_broker;

pub mod execution_source_dispatch;

// boundary-no-op: waveag-ag1 test-only test_postgres centralization; APIs and boundaries unchanged
#[cfg(test)]
pub(crate) use db::test_postgres as pg_fixture;
