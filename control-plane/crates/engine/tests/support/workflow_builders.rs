#![allow(dead_code)]

use workflow::plan::ResolvedAgent;

pub fn resolved_agent(agent_id: &str, provider: &str) -> ResolvedAgent {
    ResolvedAgent {
        agent_id: agent_id.into(),
        backend_profile_id: None,
        provider: provider.into(),
        model: None,
        effort: None,
        max_turns: None,
        temperature: None,
        prompt: None,
        permission_profile: None,
        skill_ref: None,
        skill_role: None,
        skill_snapshot_hash: None,
        requested_mcp_server_ids: Vec::new(),
        resolved_skill: None,
        output_contract: None,
        worktree_write_enabled: false,
        worktree_strategy: None,
        session_reuse_scope: None,
        session_family_id: None,
        xcode_broker_required: false,
        xcode_shim_injection_signal: false,
        requires_xcode_host_execution: false,
        xcode_prompt_lint_warnings: Vec::new(),
        toolchain_cache_policy: None,
    }
}
