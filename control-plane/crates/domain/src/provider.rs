use std::collections::BTreeMap;
use std::str::FromStr;

use serde::{Deserialize, Serialize};
use thiserror::Error;

crate::enum_text::impl_text_codec! {
    #[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Hash, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    pub enum ProviderFamily {
        Claude => "claude",
        Antigravity => "antigravity",
        Codex => "codex",
        Auggie => "auggie",
        Junie => "junie",
        OllamaText => "ollama_text",
    }
    as_str(self);
}

impl ProviderFamily {
    pub const ALL: [ProviderFamily; 6] = [
        ProviderFamily::Claude,
        ProviderFamily::Codex,
        ProviderFamily::Auggie,
        ProviderFamily::Junie,
        ProviderFamily::Antigravity,
        ProviderFamily::OllamaText,
    ];

    /// Which recognized provider families may be selected by newly admitted runs.
    pub fn is_admitted_for_new_runs(self) -> bool {
        matches!(self, Self::Claude | Self::Antigravity | Self::Codex | Self::OllamaText)
    }

    pub fn resolve(alias: impl AsRef<str>) -> Result<Self, UnknownProviderFamily> {
        let raw = alias.as_ref();
        match normalize_provider_alias(raw).as_str() {
            "claude" | "claude_acp" | "claude_agent" | "claude_agent_acp" => {
                Ok(ProviderFamily::Claude)
            }
            "codex" | "codex_acp" | "codex_cli" | "codex_cli_acp" | "openai_codex" => {
                Ok(ProviderFamily::Codex)
            }
            "auggie" | "auggie_acp" => Ok(ProviderFamily::Auggie),
            "junie" | "junie_acp" => Ok(ProviderFamily::Junie),
            "ollama_text" => Ok(ProviderFamily::OllamaText),
            "antigravity" | "antigravity_acp" | "antigravity_cli_acp" => {
                Ok(ProviderFamily::Antigravity)
            }
            _ => Err(UnknownProviderFamily {
                alias: raw.to_string(),
            }),
        }
    }

    pub fn canonicalize_alias(alias: impl AsRef<str>) -> Result<String, UnknownProviderFamily> {
        Ok(Self::resolve(alias)?.as_str().to_string())
    }

    pub fn canonicalize_known_alias(alias: impl AsRef<str>) -> Option<String> {
        Self::resolve(alias)
            .ok()
            .map(|family| family.as_str().to_string())
    }
}

impl FromStr for ProviderFamily {
    type Err = UnknownProviderFamily;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::resolve(s)
    }
}

#[derive(Clone, Debug, Error, Eq, PartialEq)]
#[error("unknown provider family alias: {alias}")]
pub struct UnknownProviderFamily {
    alias: String,
}

impl UnknownProviderFamily {
    pub fn alias(&self) -> &str {
        &self.alias
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct InvokeAgentCapacityConfig {
    pub global_active_agent_executions: usize,
    pub per_run_active_agent_executions: usize,
    pub xcode_mcp_active_invocations: usize,
    pub provider_caps: BTreeMap<ProviderFamily, usize>,
}

impl InvokeAgentCapacityConfig {
    pub fn default_provider_caps() -> BTreeMap<ProviderFamily, usize> {
        BTreeMap::from([
            (ProviderFamily::Claude, 8),
            (ProviderFamily::Codex, 10),
            (ProviderFamily::Antigravity, 4),
            (ProviderFamily::OllamaText, 1),
        ])
    }

    pub fn provider_cap(&self, family: ProviderFamily) -> usize {
        *self.provider_caps.get(&family).unwrap_or(&0)
    }
}

impl Default for InvokeAgentCapacityConfig {
    fn default() -> Self {
        Self {
            global_active_agent_executions: 20,
            per_run_active_agent_executions: 4,
            xcode_mcp_active_invocations: 4,
            provider_caps: Self::default_provider_caps(),
        }
    }
}

fn normalize_provider_alias(alias: &str) -> String {
    alias.trim().to_ascii_lowercase().replace('-', "_")
}

#[cfg(test)]
mod tests {
    #[test]
    fn ollama_text_is_an_explicit_single_slot_provider_family() {
        let family = super::ProviderFamily::resolve("ollama_text")
            .expect("bounded text provider requires a first-class scheduler family");
        assert_eq!(family.as_str(), "ollama_text");
        assert_eq!(super::InvokeAgentCapacityConfig::default().provider_cap(family), 1);
    }
    use super::{InvokeAgentCapacityConfig, ProviderFamily};

    #[test]
    fn provider_family_resolves_approved_aliases_to_canonical_values() {
        let cases = [
            ("claude", ProviderFamily::Claude),
            ("claude_acp", ProviderFamily::Claude),
            ("claude_agent", ProviderFamily::Claude),
            ("claude_agent_acp", ProviderFamily::Claude),
            ("codex", ProviderFamily::Codex),
            ("codex_acp", ProviderFamily::Codex),
            ("codex_cli", ProviderFamily::Codex),
            ("codex_cli_acp", ProviderFamily::Codex),
            ("openai_codex", ProviderFamily::Codex),
            ("auggie", ProviderFamily::Auggie),
            ("auggie_acp", ProviderFamily::Auggie),
            ("junie", ProviderFamily::Junie),
            ("junie_acp", ProviderFamily::Junie),
        ];

        for (alias, expected) in cases {
            let resolved = ProviderFamily::resolve(alias).unwrap();
            assert_eq!(resolved, expected);
            assert_eq!(
                ProviderFamily::canonicalize_alias(alias).unwrap(),
                expected.as_str()
            );
        }
    }

    #[test]
    fn p111_antigravity_has_its_own_scheduled_family() {
        for alias in ["antigravity", "antigravity_acp", "antigravity_cli_acp"] {
            let family = ProviderFamily::resolve(alias).unwrap();
            assert_eq!(family.as_str(), "antigravity");
            assert!(family.is_admitted_for_new_runs());
            assert!(ProviderFamily::ALL.contains(&family));
            assert_eq!(InvokeAgentCapacityConfig::default().provider_cap(family), 4);
        }
        assert!(ProviderFamily::resolve("gemini_acp").is_err());
    }

    #[test]
    fn provider_family_unknown_alias_fails_loudly() {
        let error = ProviderFamily::resolve("provider-that-would-bypass-caps").unwrap_err();

        assert_eq!(error.alias(), "provider-that-would-bypass-caps");
    }

    #[test]
    fn examples_agent_provider_strings_resolve_to_known_families() {
        let catalogs = [
            include_str!("../../../../examples/agents/agents.yaml"),
            include_str!("../../../../examples/agents/proposal-po-reviewer.yaml"),
        ];

        let mut checked = 0;
        for catalog in catalogs {
            for line in catalog.lines() {
                let Some((_, provider)) = line.trim().split_once("provider:") else {
                    continue;
                };
                let provider = provider.trim();
                if provider.is_empty() {
                    continue;
                }
                ProviderFamily::resolve(provider).unwrap_or_else(|error| {
                    panic!("examples/agents provider alias must resolve: {error}")
                });
                checked += 1;
            }
        }

        assert!(checked > 0, "expected examples/agents provider aliases");
    }

    #[test]
    fn invoke_agent_capacity_defaults_match_proposal_061() {
        let config = InvokeAgentCapacityConfig::default();

        assert_eq!(config.global_active_agent_executions, 20);
        assert_eq!(config.per_run_active_agent_executions, 4);
        assert_eq!(config.xcode_mcp_active_invocations, 4);
        assert_eq!(config.provider_cap(ProviderFamily::Claude), 8);
        assert_eq!(config.provider_cap(ProviderFamily::Codex), 10);
        assert_eq!(config.provider_cap(ProviderFamily::Antigravity), 4);
        assert!(!ProviderFamily::Auggie.is_admitted_for_new_runs());
        assert!(!ProviderFamily::Junie.is_admitted_for_new_runs());
        assert!(!config.provider_caps.contains_key(&ProviderFamily::Auggie));
        assert!(!config.provider_caps.contains_key(&ProviderFamily::Junie));
    }
}
