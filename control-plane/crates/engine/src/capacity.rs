use domain::provider::{InvokeAgentCapacityConfig, ProviderFamily};

const GLOBAL_CAP_ENV: &str = "CHAINWORKS_INVOKE_AGENT_GLOBAL_CAP";
const PER_RUN_CAP_ENV: &str = "CHAINWORKS_INVOKE_AGENT_PER_RUN_CAP";
const XCODE_MCP_CAP_ENV: &str = "CHAINWORKS_INVOKE_AGENT_XCODE_MCP_CAP";
const MAX_GLOBAL_CAP: usize = 100;
const MAX_PER_RUN_CAP: usize = 20;
const MAX_XCODE_MCP_CAP: usize = 16;
const MAX_PROVIDER_CAP: usize = 50;

pub fn load_invoke_agent_capacity_config_from_env() -> InvokeAgentCapacityConfig {
    invoke_agent_capacity_config_from_lookup(|key| std::env::var(key).ok())
}

// boundary-no-op: Retiring unused APIs preserves active admission, receipt schemas and caller authorization.
pub fn invoke_agent_capacity_config_from_lookup(
    lookup: impl Fn(&str) -> Option<String>,
) -> InvokeAgentCapacityConfig {
    let defaults = InvokeAgentCapacityConfig::default();
    let global_active_agent_executions = lookup_usize(&lookup, GLOBAL_CAP_ENV)
        .map(|value| clamp_cap(GLOBAL_CAP_ENV, value, MAX_GLOBAL_CAP))
        .unwrap_or(defaults.global_active_agent_executions);
    let per_run_active_agent_executions = lookup_usize(&lookup, PER_RUN_CAP_ENV)
        .map(|value| clamp_cap(PER_RUN_CAP_ENV, value, MAX_PER_RUN_CAP))
        .unwrap_or(defaults.per_run_active_agent_executions);
    let xcode_mcp_active_invocations = lookup_usize(&lookup, XCODE_MCP_CAP_ENV)
        .map(|value| clamp_cap(XCODE_MCP_CAP_ENV, value, MAX_XCODE_MCP_CAP))
        .unwrap_or(defaults.xcode_mcp_active_invocations);

    let mut provider_caps = defaults.provider_caps;
    for (&family, cap) in &mut provider_caps {
        let env_key = provider_cap_env_key(family);
        if let Some(value) = lookup_usize(&lookup, &env_key) {
            *cap = clamp_cap(&env_key, value, MAX_PROVIDER_CAP);
        }
    }

    InvokeAgentCapacityConfig {
        global_active_agent_executions,
        per_run_active_agent_executions,
        xcode_mcp_active_invocations,
        provider_caps,
    }
}

fn lookup_usize(lookup: &impl Fn(&str) -> Option<String>, key: &str) -> Option<usize> {
    lookup(key).and_then(|value| value.parse::<usize>().ok())
}

fn clamp_cap(key: &str, value: usize, max: usize) -> usize {
    if value > max {
        tracing::warn!(
            env_var = key,
            requested = value,
            clamped_to = max,
            "InvokeAgent capacity override exceeds local safety cap"
        );
        max
    } else {
        value
    }
}

fn provider_cap_env_key(family: ProviderFamily) -> String {
    format!(
        "CHAINWORKS_INVOKE_AGENT_PROVIDER_CAP_{}",
        family.as_str().to_ascii_uppercase()
    )
}

#[cfg(test)]
mod tests {
    use super::invoke_agent_capacity_config_from_lookup;
    use domain::provider::ProviderFamily;

    #[test]
    fn proposal_061_capacity_config_loads_defaults_without_env() {
        let config = invoke_agent_capacity_config_from_lookup(|_| None);

        assert_eq!(config.global_active_agent_executions, 20);
        assert_eq!(config.per_run_active_agent_executions, 4);
        assert_eq!(config.xcode_mcp_active_invocations, 4);
        assert_eq!(config.provider_cap(ProviderFamily::Claude), 8);
        assert_eq!(config.provider_cap(ProviderFamily::Antigravity), 4);
        assert_eq!(config.provider_cap(ProviderFamily::Codex), 10);
        assert!(!config.provider_caps.contains_key(&ProviderFamily::Auggie));
        assert!(!config.provider_caps.contains_key(&ProviderFamily::Junie));
    }

    #[test]
    fn proposal_061_capacity_config_accepts_environment_compatible_overrides() {
        let config = invoke_agent_capacity_config_from_lookup(|key| match key {
            "CHAINWORKS_INVOKE_AGENT_GLOBAL_CAP" => Some("12".into()),
            "CHAINWORKS_INVOKE_AGENT_PER_RUN_CAP" => Some("3".into()),
            "CHAINWORKS_INVOKE_AGENT_XCODE_MCP_CAP" => Some("6".into()),
            "CHAINWORKS_INVOKE_AGENT_PROVIDER_CAP_ANTIGRAVITY" => Some("2".into()),
            "CHAINWORKS_INVOKE_AGENT_PROVIDER_CAP_CODEX" => Some("5".into()),
            "CHAINWORKS_INVOKE_AGENT_PROVIDER_CAP_AUGGIE"
            | "CHAINWORKS_INVOKE_AGENT_PROVIDER_CAP_JUNIE" => Some("3".into()),
            _ => None,
        });

        assert_eq!(config.global_active_agent_executions, 12);
        assert_eq!(config.per_run_active_agent_executions, 3);
        assert_eq!(config.xcode_mcp_active_invocations, 6);
        assert_eq!(config.provider_cap(ProviderFamily::Claude), 8);
        assert_eq!(config.provider_cap(ProviderFamily::Antigravity), 2);
        assert_eq!(config.provider_cap(ProviderFamily::Codex), 5);
        assert_eq!(config.provider_caps.len(), 3);
        assert!(!config.provider_caps.contains_key(&ProviderFamily::Auggie));
        assert!(!config.provider_caps.contains_key(&ProviderFamily::Junie));
    }

    #[test]
    fn p111_antigravity_capacity_uses_its_own_override() {
        let config = invoke_agent_capacity_config_from_lookup(|key| match key {
            "CHAINWORKS_INVOKE_AGENT_PROVIDER_CAP_ANTIGRAVITY" => Some("2".into()),
            _ => None,
        });

        let family = ProviderFamily::resolve("antigravity_acp").unwrap();
        assert_eq!(config.provider_cap(family), 2);
        assert_eq!(config.global_active_agent_executions, 20);
        assert_eq!(config.per_run_active_agent_executions, 4);
    }

    #[test]
    fn proposal_061_capacity_config_clamps_unreasonable_overrides() {
        let config = invoke_agent_capacity_config_from_lookup(|key| match key {
            "CHAINWORKS_INVOKE_AGENT_GLOBAL_CAP" => Some("999999".into()),
            "CHAINWORKS_INVOKE_AGENT_PER_RUN_CAP" => Some("999999".into()),
            "CHAINWORKS_INVOKE_AGENT_XCODE_MCP_CAP" => Some("999999".into()),
            "CHAINWORKS_INVOKE_AGENT_PROVIDER_CAP_CLAUDE" => Some("999999".into()),
            _ => None,
        });

        assert_eq!(config.global_active_agent_executions, 100);
        assert_eq!(config.per_run_active_agent_executions, 20);
        assert_eq!(config.xcode_mcp_active_invocations, 16);
        assert_eq!(config.provider_cap(ProviderFamily::Claude), 50);
    }
}
