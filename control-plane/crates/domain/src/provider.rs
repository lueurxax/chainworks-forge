use std::collections::BTreeMap;
use std::str::FromStr;

use serde::{Deserialize, Serialize};
use thiserror::Error;

/// The bounded proposal writer has one reviewed model and one initial bundle.
/// Admission and the live adapter must enforce exactly the same contract.
pub const OLLAMA_TEXT_PINNED_MODEL: &str =
    "muse-glimmer-1.5:30b-nvfp4@sha256:4cf00de1d52460d18f0db1f3af41f2be666c46e95aa6b8f0120d923f9a6b63ab";
/// Previously admitted runs keep their exact catalog binding on resume.
pub const OLLAMA_TEXT_PREVIOUS_MODEL: &str = "qwen3.8:27b-dflash2-nvfp4@sha256:101561134c0159bc01bccaa939fdea35c8e885bb16ad6654d3255fa0dd481c41";

const FROZEN_QWEN4: &str =
    "qwen4:35b-a3b-nvfp4@sha256:3586b16b4539c00b95fe3314a68008c45077540e0b490edea14495a1c22dcfb0";

pub fn ollama_text_pin(model: Option<&str>, frozen: bool) -> Option<&'static str> {
    match model {
        Some(OLLAMA_TEXT_PINNED_MODEL) => Some(OLLAMA_TEXT_PINNED_MODEL),
        Some(FROZEN_QWEN4) if frozen => Some(FROZEN_QWEN4),
        Some(OLLAMA_TEXT_PREVIOUS_MODEL) if frozen => Some(OLLAMA_TEXT_PREVIOUS_MODEL),
        _ => None,
    }
}

pub const OLLAMA_TEXT_REFINEMENT_OUTPUTS: [&str; 3] = [
    "proposal_current",
    "proposal_revision_summary",
    "proposal_feedback_coverage",
];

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
        Self::Claude,
        Self::Codex,
        Self::Auggie,
        Self::Junie,
        Self::Antigravity,
        Self::OllamaText,
    ];

    pub fn is_admitted_for_new_runs(self) -> bool {
        matches!(
            self,
            Self::Claude | Self::Antigravity | Self::Codex | Self::OllamaText
        )
    }

    pub fn resolve(alias: impl AsRef<str>) -> Result<Self, UnknownProviderFamily> {
        let raw = alias.as_ref();
        match raw.trim().to_ascii_lowercase().replace('-', "_").as_str() {
            "claude" | "claude_acp" | "claude_agent" | "claude_agent_acp" => Ok(Self::Claude),
            "codex" | "codex_acp" | "codex_cli" | "codex_cli_acp" | "openai_codex" => {
                Ok(Self::Codex)
            }
            "auggie" | "auggie_acp" => Ok(Self::Auggie),
            "junie" | "junie_acp" => Ok(Self::Junie),
            "ollama_text" => Ok(Self::OllamaText),
            "antigravity" | "antigravity_acp" | "antigravity_cli_acp" => Ok(Self::Antigravity),
            _ => Err(UnknownProviderFamily {
                alias: raw.to_string(),
            }),
        }
    }

    pub fn canonicalize_alias(alias: impl AsRef<str>) -> Result<String, UnknownProviderFamily> {
        Ok(Self::resolve(alias)?.as_str().to_string())
    }

    pub fn canonicalize_known_alias(alias: impl AsRef<str>) -> Option<String> {
        Self::resolve(alias).ok().map(|f| f.as_str().to_string())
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

#[cfg(test)]
mod tests {
    use super::{InvokeAgentCapacityConfig, ProviderFamily as F};

    #[test]
    fn ollama_text_is_an_explicit_single_slot_provider_family() {
        let family = F::resolve("ollama_text").expect("ollama_text family");
        assert_eq!(family.as_str(), "ollama_text");
        assert_eq!(InvokeAgentCapacityConfig::default().provider_cap(family), 1);
    }

    #[test]
    fn provider_family_resolves_approved_aliases_to_canonical_values() {
        for (alias, expected) in [
            ("claude", F::Claude),
            ("claude_acp", F::Claude),
            ("claude_agent", F::Claude),
            ("claude_agent_acp", F::Claude),
            ("codex", F::Codex),
            ("codex_acp", F::Codex),
            ("codex_cli", F::Codex),
            ("codex_cli_acp", F::Codex),
            ("openai_codex", F::Codex),
            ("auggie", F::Auggie),
            ("auggie_acp", F::Auggie),
            ("junie", F::Junie),
            ("junie_acp", F::Junie),
        ] {
            assert_eq!(F::resolve(alias).unwrap(), expected);
            assert_eq!(F::canonicalize_alias(alias).unwrap(), expected.as_str());
        }
    }

    #[test]
    fn p111_antigravity_has_its_own_scheduled_family() {
        for alias in ["antigravity", "antigravity_acp", "antigravity_cli_acp"] {
            let f = F::resolve(alias).unwrap();
            assert_eq!(f.as_str(), "antigravity");
            assert!(f.is_admitted_for_new_runs() && F::ALL.contains(&f));
            assert_eq!(InvokeAgentCapacityConfig::default().provider_cap(f), 4);
        }
        assert!(F::resolve("gemini_acp").is_err());
    }

    #[test]
    fn provider_family_unknown_alias_fails_loudly() {
        let err = F::resolve("provider-that-would-bypass-caps").unwrap_err();
        assert_eq!(err.alias(), "provider-that-would-bypass-caps");
    }

    #[test]
    fn examples_agent_provider_strings_resolve_to_known_families() {
        let mut checked = 0;
        for catalog in [
            include_str!("../../../../examples/agents/agents.yaml"),
            include_str!("../../../../examples/agents/proposal-po-reviewer.yaml"),
        ] {
            for p in catalog
                .lines()
                .filter_map(|l| l.trim().split_once("provider:").map(|(_, p)| p.trim()))
                .filter(|p| !p.is_empty())
            {
                F::resolve(p).unwrap_or_else(|e| panic!("provider alias must resolve: {e}"));
                checked += 1;
            }
        }
        assert!(checked > 0, "expected examples/agents provider aliases");
    }

    #[test]
    fn invoke_agent_capacity_defaults_match_proposal_061() {
        let cfg = InvokeAgentCapacityConfig::default();
        assert_eq!(
            (
                cfg.global_active_agent_executions,
                cfg.per_run_active_agent_executions,
                cfg.xcode_mcp_active_invocations
            ),
            (20, 4, 4)
        );
        assert_eq!(
            (
                cfg.provider_cap(F::Claude),
                cfg.provider_cap(F::Codex),
                cfg.provider_cap(F::Antigravity)
            ),
            (8, 10, 4)
        );
        for legacy in [F::Auggie, F::Junie] {
            assert!(!legacy.is_admitted_for_new_runs() && !cfg.provider_caps.contains_key(&legacy));
        }
    }
}
