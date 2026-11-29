// boundary-no-op: retry routing retains its provider authorization and frozen profile checks.
use domain::agent::{AgentExecutionRuntimeFacts, AgentFailureKind, AgentOutputSettlement};
use domain::provider::ProviderFamily::{self, Claude, Codex, Gemini, Junie};

#[derive(Clone, Copy)]
pub(crate) enum HealthFallbackTask {
    CodeWriter { proposal_review: bool },
    ReviewAggregation,
    ProposalAuthoring,
    ProposalReview { design: bool },
    DocsGuardian,
    SecurityChecker,
    PrepushReviewer,
}

#[derive(Clone, Copy)]
pub(crate) enum HealthFallbackRoute {
    Automatic,
    TargetedRetry,
}

impl HealthFallbackTask {
    pub(crate) fn classify<'a>(
        agent_id: &str,
        mut outputs: impl Iterator<Item = &'a str>,
        output_contract: Option<&str>,
    ) -> Option<Self> {
        let proposal_review = output_contract == Some("proposal_review_v1");
        let task = match agent_id {
            "code_writer"
                if output_contract == Some("implementation_self_assessment_v2")
                    || outputs.any(|output| {
                        matches!(
                            output,
                            "implementation_progress"
                                | "implementation_self_assessment"
                                | "implementation_self_assessment_v2"
                                | "changed_files_manifest"
                                | "tests_result"
                        )
                    }) =>
            {
                Self::CodeWriter { proposal_review }
            }
            "lead_orchestrator" if outputs.any(|output| output == "proposal_review_summary") => {
                Self::ReviewAggregation
            }
            "proposal_writer" if outputs.any(|output| output == "proposal_current") => {
                Self::ProposalAuthoring
            }
            "docs_guardian" if output_contract == Some("docs_report_v1") => Self::DocsGuardian,
            "security_checker" if output_contract == Some("security_report_v1") => {
                Self::SecurityChecker
            }
            "prepush_code_reviewer" if output_contract == Some("prepush_review_v1") => {
                Self::PrepushReviewer
            }
            _ if proposal_review => Self::ProposalReview {
                design: agent_id.contains("ui")
                    || agent_id.contains("ux")
                    || agent_id.contains("macos"),
            },
            _ => return None,
        };
        Some(task)
    }

    pub(crate) fn uses_historical_junie_bridge(self, provider: &str) -> bool {
        matches!(self, Self::CodeWriter { .. }) && source_family(provider) == Some(Junie)
    }

    /// Profile names are frozen catalog IDs, ordered by preference for each dispatch path.
    pub(crate) fn candidates(
        self,
        provider: &str,
        route: HealthFallbackRoute,
    ) -> &'static [&'static str] {
        let family = source_family(provider);
        let targeted = matches!(route, HealthFallbackRoute::TargetedRetry);
        match self {
            Self::CodeWriter { .. } if family == Some(Junie) => &["claude_builder_high"],
            Self::CodeWriter {
                proposal_review: false,
            } if !targeted => &[],
            Self::CodeWriter { .. } => review_candidates(family, false, route),
            Self::ReviewAggregation => &["codex_writer_high", "codex_architect_high"],
            Self::ProposalAuthoring if family == Some(Codex) => {
                &["claude_writer_high", "claude_product_high"]
            }
            Self::ProposalAuthoring => &["codex_writer_high", "codex_architect_high"],
            Self::ProposalReview { design } => review_candidates(family, design, route),
            Self::DocsGuardian if family == Some(Gemini) => &[
                "claude_docs_medium",
                "claude_design_medium",
                "codex_architect_high",
            ],
            Self::DocsGuardian => &[
                "gemini_docs_flash",
                "claude_docs_medium",
                "codex_architect_high",
            ],
            Self::SecurityChecker if family == Some(Claude) => &[
                "codex_architect_high",
                "codex_audit_high",
                "codex_writer_high",
            ],
            Self::SecurityChecker => &["claude_security_high", "claude_product_high"],
            Self::PrepushReviewer if family == Some(Claude) => {
                &["codex_architect_high", "codex_writer_high"]
            }
            Self::PrepushReviewer => &["claude_prepush_medium", "claude_product_high"],
        }
    }
}

fn review_candidates(
    family: Option<ProviderFamily>,
    design: bool,
    route: HealthFallbackRoute,
) -> &'static [&'static str] {
    let automatic = matches!(route, HealthFallbackRoute::Automatic);
    match family {
        Some(Codex) if automatic && design => &["claude_design_medium", "claude_product_high"],
        Some(Codex) => &["claude_product_high", "claude_design_medium"],
        Some(Gemini) | Some(Junie) | None if !automatic || family == Some(Gemini) => {
            if design {
                &[
                    "claude_design_medium",
                    "claude_product_high",
                    "codex_architect_high",
                ]
            } else {
                &["claude_product_high", "codex_architect_high"]
            }
        }
        _ => &["codex_architect_high", "codex_writer_high"],
    }
}

fn source_family(provider: &str) -> Option<ProviderFamily> {
    match provider {
        "claude" | "claude_acp" => Some(Claude),
        "codex" | "codex_acp" => Some(Codex),
        "gemini" | "gemini_acp" => Some(Gemini),
        "junie" | "junie_acp" => Some(Junie),
        _ => None,
    }
}

pub(crate) fn is_health_fallback_source_provider(provider: &str) -> bool {
    source_family(provider).is_some()
}

pub(crate) fn same_provider_family_for_health_fallback(left: &str, right: &str) -> bool {
    source_family(left).is_some_and(|family| source_family(right) == Some(family))
}

pub(crate) fn is_health_fallback_eligible_task(
    agent_id: &str,
    outputs: &[String],
    output_contract: Option<&str>,
) -> bool {
    HealthFallbackTask::classify(
        agent_id,
        outputs.iter().map(String::as_str),
        output_contract,
    )
    .is_some()
}

pub(crate) fn run_local_health_fallback_profile_candidates(
    agent_id: &str,
    outputs: &[String],
    output_contract: Option<&str>,
    provider: &str,
) -> &'static [&'static str] {
    HealthFallbackTask::classify(
        agent_id,
        outputs.iter().map(String::as_str),
        output_contract,
    )
    .map_or(&[], |task| {
        task.candidates(provider, HealthFallbackRoute::Automatic)
    })
}

pub(crate) fn provider_health_fallback_failure(facts: &AgentExecutionRuntimeFacts) -> bool {
    matches!(
        facts.failure_kind.as_ref(),
        Some(AgentFailureKind::ProviderQuota)
            | Some(AgentFailureKind::MissingRequiredOutputs)
            | Some(AgentFailureKind::ProviderTimeout)
            | Some(AgentFailureKind::TransportClosed)
            | Some(AgentFailureKind::TransportEpipe)
            | Some(AgentFailureKind::TransportProtocolError)
    ) || facts.output_settlement == AgentOutputSettlement::MissingRequiredOutputs
}
