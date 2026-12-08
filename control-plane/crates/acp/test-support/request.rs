//! Inert execution request fields shared by ACP test scenarios.
//! Each caller supplies its identifiers, workspace, prompt and provider.
use super::ExecutionRequest;
use domain::discovery::LegacyBroadDiscoveryPolicy;
use domain::ids::RunId;
use uuid::Uuid;

pub(crate) fn execution_request() -> ExecutionRequest {
    ExecutionRequest {
        agent_execution_id: None,
        run_id: RunId(Uuid::nil()),
        stage_execution_id: None,
        stage_id: String::new(),
        attempt_number: 1,
        agent_id: String::new(),
        provider: String::new(),
        model: None,
        effort: None,
        workspace_root: String::new(),
        prompt: String::new(),
        input_manifest: None,
        worktree_root: None,
        worktree_write_enabled: false,
        worktree_strategy: None,
        expected_output_paths: Vec::new(),
        expected_outputs: Vec::new(),
        keep_session_alive: false,
        reuse_existing_session: false,
        session_generation_id: None,
        provider_session_id: None,
        provider_runtime_home: None,
        mcp_servers: Vec::new(),
        chainworks_meta_root: None,
        approved_metadata_root: None,
        legacy_broad_discovery_policy: LegacyBroadDiscoveryPolicy::Disabled,
        xcode_shim_injection_signal: false,
        requires_xcode_host_execution: false,
        owner_kind: String::new(),
        owner_id: None,
        origin_stage_id: None,
        origin_stage_execution_id: None,
        mediation_record_id: None,
        toolchain_home: None,
        toolchain_go_scope_enabled: false,
        p079_repair_canonical_paths: None,
    }
}
