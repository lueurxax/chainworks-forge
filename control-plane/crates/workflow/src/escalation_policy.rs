//! escalation_policy_v1 YAML parser and compile-time validation.

use std::collections::{BTreeMap, HashMap, HashSet};

use anyhow::{anyhow, bail, ensure, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::catalog::AgentCatalogFile;
use crate::plan::EscalationPolicySnapshot;

pub const SCHEMA_VERSION: &str = "escalation_policy_v1";
pub const PAYLOAD_JSON_MAX_BYTES: usize = 64 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum EscalationTriggerYaml {
    RepeatedSameBlockerDigest,
    ContractOutputFailure,
    StaleNoOutput,
    ProviderQuotaExhausted,
    TransportFailure,
    LoopBudgetThreshold,
    OperatorForcedReservedRejected,
}

impl EscalationTriggerYaml {
    pub fn as_raw_str(&self) -> &'static str {
        match self {
            Self::RepeatedSameBlockerDigest => "repeated_same_blocker_digest",
            Self::ContractOutputFailure => "contract_output_failure",
            Self::StaleNoOutput => "stale_no_output",
            Self::ProviderQuotaExhausted => "provider_quota_exhausted",
            Self::TransportFailure => "transport_failure",
            Self::LoopBudgetThreshold => "loop_budget_threshold",
            Self::OperatorForcedReservedRejected => "operator_forced_reserved_rejected",
        }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct AppliesToYaml {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backend_profile_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stage_id: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct EscalationTierYaml {
    pub tier_id: String,
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backend_profile_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_attempts: Option<u32>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct EscalationPolicyYaml {
    pub policy_id: String,
    pub schema_version: String,
    pub enabled_default: bool,
    pub applies_to: AppliesToYaml,
    pub max_chain_attempts: u32,
    pub max_chain_wall_clock_seconds: u64,
    pub triggers: Vec<EscalationTriggerYaml>,
    pub tiers: Vec<EscalationTierYaml>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EscalationCompileDiagnostic {
    pub policy_id: String,
    pub pause_reason_code: &'static str,
    pub detail: String,
}

const POLICY_YAML_MAX_BYTES: usize = 64 * 1024;
const POLICY_MAX_TIERS: usize = 32;
const POLICY_MAX_TRIGGERS: usize = 16;
const POLICY_ID_MAX_LEN: usize = 64;

fn is_safe_id(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= POLICY_ID_MAX_LEN
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | ':' | '-'))
}

fn ensure_safe_id(scope: &str, field: &str, val: &str) -> Result<()> {
    ensure!(
        is_safe_id(val),
        "{scope}: {field} must be 1-{POLICY_ID_MAX_LEN} ASCII alphanumeric/_.:-characters (P058-SEC-L1)"
    );
    Ok(())
}

pub fn parse_policy(yaml_str: &str) -> Result<EscalationPolicyYaml> {
    let len = yaml_str.len();
    ensure!(
        len <= POLICY_YAML_MAX_BYTES,
        "escalation_policy_v1 input exceeds maximum size of {POLICY_YAML_MAX_BYTES} bytes (got {len}); use a shorter policy document (P058-SEC-M1)"
    );
    let policy: EscalationPolicyYaml = serde_yaml::from_str(yaml_str)
        .map_err(|e| anyhow!("escalation_policy_v1 parse error: {e}"))?;
    validate_policy_structure(&policy)?;
    Ok(policy)
}

fn diag(policy_id: &str, code: &'static str, detail: String) -> EscalationCompileDiagnostic {
    EscalationCompileDiagnostic {
        policy_id: policy_id.into(),
        pause_reason_code: code,
        detail,
    }
}

pub fn validate_policy_structure(p: &EscalationPolicyYaml) -> Result<()> {
    let pid = &p.policy_id;
    ensure_safe_id("escalation_policy_v1", "policy_id", pid)?;
    let scope = format!("escalation_policy_v1 '{pid}'");
    ensure!(
        p.schema_version == SCHEMA_VERSION,
        "{scope}: schema_version must be '{SCHEMA_VERSION}'; got '{}'",
        p.schema_version
    );
    ensure!(!p.tiers.is_empty(), "{scope}: tiers must not be empty");
    ensure!(
        p.tiers.len() <= POLICY_MAX_TIERS,
        "{scope}: tiers must not exceed {POLICY_MAX_TIERS} entries; got {} (P058-SEC-M1)",
        p.tiers.len()
    );
    ensure!(
        !p.triggers.is_empty(),
        "{scope}: triggers must not be empty"
    );
    ensure!(
        p.triggers.len() <= POLICY_MAX_TRIGGERS,
        "{scope}: triggers must not exceed {POLICY_MAX_TRIGGERS} entries; got {} (P058-SEC-M1)",
        p.triggers.len()
    );
    for (field, val) in [
        ("applies_to.agent_id", &p.applies_to.agent_id),
        (
            "applies_to.backend_profile_id",
            &p.applies_to.backend_profile_id,
        ),
        ("applies_to.stage_id", &p.applies_to.stage_id),
    ] {
        if let Some(id) = val {
            ensure_safe_id(&scope, field, id)?;
        }
    }
    let at = &p.applies_to;
    ensure!(
        at.agent_id.is_some() || at.backend_profile_id.is_some() || at.stage_id.is_some(),
        "{scope}: applies_to must set at least one of agent_id, backend_profile_id, or stage_id"
    );
    ensure!(
        !(at.agent_id.is_some() && at.backend_profile_id.is_some()),
        "{scope}: applies_to combining agent_id and backend_profile_id is not a recognised binding pattern and will never be matched at runtime; use a single specificity axis or a recognised two-field combination (stage_id+agent_id or stage_id+backend_profile_id) (escalation_policy_ambiguous_at_compile)"
    );
    for t in &p.tiers {
        validate_tier_structure(&scope, t)?;
    }
    Ok(())
}

fn validate_tier_structure(scope: &str, t: &EscalationTierYaml) -> Result<()> {
    ensure_safe_id(scope, "tier_id", &t.tier_id)?;
    let ts = format!("{scope} tier '{}'", t.tier_id);
    match t.kind.as_str() {
        "backend_profile" => {
            let bp = t.backend_profile_id.as_deref().ok_or_else(|| anyhow!("{ts}: kind 'backend_profile' requires backend_profile_id"))?;
            ensure_safe_id(&ts, "backend_profile_id", bp)?;
            ensure!(t.max_attempts.is_some(), "{ts}: kind 'backend_profile' requires max_attempts");
        }
        "same_backend_retry" | "lead_mediation" => {
            ensure!(t.max_attempts.is_some(), "{ts}: kind '{}' requires max_attempts", t.kind);
        }
        "pause" => {}
        other => bail!("{ts}: unknown kind '{other}'; expected one of: same_backend_retry, backend_profile, lead_mediation, pause"),
    }
    Ok(())
}

pub fn validate_policies_against_catalog(
    cat: &AgentCatalogFile,
) -> Vec<EscalationCompileDiagnostic> {
    let Some(policies) = cat.escalation_policies.as_deref().filter(|p| !p.is_empty()) else {
        return Vec::new();
    };
    let has_bp = |id: &str| {
        cat.backend_profiles
            .as_ref()
            .is_some_and(|m| m.contains_key(id))
    };
    let has_ag = |id: &str| {
        cat.agents
            .as_deref()
            .is_some_and(|a| a.iter().any(|x| x.id == id))
    };
    let mut diags = Vec::new();
    for p in policies {
        let pid = &p.policy_id;
        if let Some(bp) = p
            .applies_to
            .backend_profile_id
            .as_deref()
            .filter(|id| !has_bp(id))
        {
            diags.push(diag(
                pid,
                "escalation_policy_unknown_backend_profile",
                format!("policy '{pid}' applies_to.backend_profile_id '{bp}' does not exist in catalog; the policy would compile but never match any agent execution at runtime"),
            ));
        }
        if let Some(aid) = p.applies_to.agent_id.as_deref().filter(|id| !has_ag(id)) {
            diags.push(diag(
                pid,
                "escalation_policy_ambiguous_at_compile",
                format!("policy '{pid}' applies_to.agent_id '{aid}' does not exist in the agent catalog; the policy would compile but never match any agent execution at runtime"),
            ));
        }
        for t in p.tiers.iter().filter(|t| t.kind == "backend_profile") {
            if let Some(bp) = t.backend_profile_id.as_deref().filter(|id| !has_bp(id)) {
                diags.push(diag(
                    pid,
                    "escalation_policy_unknown_backend_profile",
                    format!(
                        "policy '{pid}' tier '{}' references unknown backend_profile_id '{bp}'",
                        t.tier_id
                    ),
                ));
            }
        }
    }
    diags
}

pub fn validate_policies_for_ambiguous_bindings(
    policies: &[EscalationPolicyYaml],
    agent_to_profile: &HashMap<&str, &str>,
) -> Vec<EscalationCompileDiagnostic> {
    type Key<'a> = (Option<&'a str>, Option<&'a str>, Option<&'a str>);
    let mut by_key: HashMap<Key<'_>, Vec<&str>> = HashMap::new();
    for p in policies {
        let key = (
            p.applies_to.agent_id.as_deref(),
            p.applies_to.backend_profile_id.as_deref(),
            p.applies_to.stage_id.as_deref(),
        );
        by_key.entry(key).or_default().push(&p.policy_id);
    }
    let mut diags = Vec::new();
    for ((aid, bp, stage), ids) in &by_key {
        if ids.len() > 1 {
            for &pid in ids {
                let others: Vec<_> = ids.iter().copied().filter(|&x| x != pid).collect();
                diags.push(diag(
                    pid,
                    "escalation_policy_ambiguous_at_compile",
                    format!("policy '{pid}' has the same applies_to binding (agent_id={aid:?}, backend_profile_id={bp:?}, stage_id={stage:?}) as: {}", others.join(", ")),
                ));
            }
        }
    }
    for ap in policies
        .iter()
        .filter(|p| p.applies_to.agent_id.is_some() && p.applies_to.backend_profile_id.is_none())
    {
        let aid = ap.applies_to.agent_id.as_deref().unwrap();
        let Some(&prof) = agent_to_profile.get(aid) else {
            continue;
        };
        let stage = ap.applies_to.stage_id.as_deref();
        for pp in policies.iter().filter(|p| {
            p.applies_to.agent_id.is_none()
                && p.applies_to.backend_profile_id.as_deref() == Some(prof)
                && p.applies_to.stage_id.as_deref() == stage
        }) {
            let (ad, pd, in_s) = match stage {
                Some(s) => (
                    format!("stage_id={s:?}, agent_id={aid:?}"),
                    format!("stage_id={s:?}, backend_profile_id={prof:?}"),
                    format!(" in stage '{s}'"),
                ),
                None => (
                    format!("agent_id={aid:?}"),
                    format!("backend_profile_id={prof:?}"),
                    String::new(),
                ),
            };
            for (pid, d1, other, d2) in [
                (&ap.policy_id, &ad, &pp.policy_id, &pd),
                (&pp.policy_id, &pd, &ap.policy_id, &ad),
            ] {
                diags.push(diag(
                    pid,
                    "escalation_policy_ambiguous_at_compile",
                    format!("policy '{pid}' ({d1}) and policy '{other}' ({d2}) have equal specificity and both match agent '{aid}' which uses profile '{prof}'{in_s}; declare deterministic precedence or use a single binding axis"),
                ));
            }
        }
    }
    diags
}

pub fn validate_policies_for_unsafe_stage_bindings(
    policies: &[EscalationPolicyYaml],
    unsafe_stage_ids: &HashSet<String>,
    unsafe_agent_ids: &HashSet<String>,
    unsafe_backend_profile_ids: &HashSet<String>,
) -> Vec<EscalationCompileDiagnostic> {
    let mut diags = Vec::new();
    for p in policies {
        for (sel, set, kind, suffix) in [
            (
                p.applies_to.stage_id.as_deref(),
                unsafe_stage_ids,
                "side-effect/release stage",
                "",
            ),
            (
                p.applies_to.agent_id.as_deref(),
                unsafe_agent_ids,
                "agent",
                " which runs in a side-effect/release stage",
            ),
            (
                p.applies_to.backend_profile_id.as_deref(),
                unsafe_backend_profile_ids,
                "backend_profile",
                " which is used by an agent running in a side-effect/release stage",
            ),
        ] {
            if let Some(id) = sel.filter(|id| set.contains(*id)) {
                let msg = format!("policy '{}' targets {kind} '{id}'{suffix}; auto-escalation on manual-gate and release stages is not permitted", p.policy_id);
                diags.push(diag(
                    &p.policy_id,
                    "escalation_policy_unsafe_for_side_effect_stage",
                    msg,
                ));
            }
        }
    }
    diags
}

pub fn validate_applies_to_stage_selectors(
    policies: &[EscalationPolicyYaml],
    all_stage_ids: &HashSet<String>,
) -> Vec<EscalationCompileDiagnostic> {
    policies
        .iter()
        .filter_map(|p| {
            let sid = p.applies_to.stage_id.as_deref()?;
            let msg = format!("policy '{}' applies_to.stage_id '{sid}' does not exist in the workflow states; the policy would compile but never match any agent execution at runtime", p.policy_id);
            (!all_stage_ids.contains(sid)).then(|| diag(&p.policy_id, "escalation_policy_ambiguous_at_compile", msg))
        })
        .collect()
}

fn sorted_key_json(value: &serde_json::Value) -> String {
    match value {
        serde_json::Value::Object(map) => {
            let sorted: BTreeMap<&str, &serde_json::Value> =
                map.iter().map(|(k, v)| (k.as_str(), v)).collect();
            let inner: Vec<_> = sorted
                .iter()
                .map(|(k, v)| {
                    format!(
                        "{}:{}",
                        serde_json::to_string(*k).unwrap_or_else(|_| format!("\"{k}\"")),
                        sorted_key_json(v)
                    )
                })
                .collect();
            format!("{{{}}}", inner.join(","))
        }
        serde_json::Value::Array(arr) => format!(
            "[{}]",
            arr.iter()
                .map(sorted_key_json)
                .collect::<Vec<_>>()
                .join(",")
        ),
        _ => serde_json::to_string(value).unwrap_or_else(|_| "null".into()),
    }
}

pub fn compute_policy_hash(policy: &EscalationPolicyYaml) -> Result<String> {
    let val = serde_json::to_value(policy)
        .map_err(|e| anyhow!("policy hash serialization failed: {e}"))?;
    Ok(format!(
        "sha256:{:x}",
        Sha256::digest(sorted_key_json(&val).as_bytes())
    ))
}

#[derive(Debug, Clone)]
pub struct ResolvedEscalationPolicy {
    pub policy_id: String,
    pub policy_hash: String,
    pub first_tier_id: String,
    pub first_tier_kind_raw: String,
}

pub fn resolve_policy_for_agent(
    policies: &[EscalationPolicySnapshot],
    stage_id: &str,
    agent_id: &str,
    backend_profile_id: Option<&str>,
) -> Option<ResolvedEscalationPolicy> {
    let mut best: Option<(u8, &EscalationPolicySnapshot)> = None;
    for p in policies.iter().filter(|p| p.enabled_default) {
        let key = (
            p.applies_to_stage_id.as_deref(),
            p.applies_to_agent_id.as_deref(),
            p.applies_to_backend_profile_id.as_deref(),
        );
        let score: u8 = match key {
            (Some(s), Some(a), None) if s == stage_id && a == agent_id => 5,
            (Some(s), None, Some(bp)) if s == stage_id && backend_profile_id == Some(bp) => 4,
            (Some(s), None, None) if s == stage_id => 3,
            (None, Some(a), None) if a == agent_id => 2,
            (None, None, Some(bp)) if backend_profile_id == Some(bp) => 1,
            _ => continue,
        };
        if best.is_none_or(|(prev, _)| score > prev) {
            best = Some((score, p));
        }
    }
    best.and_then(|(_, p)| {
        let first = p.tiers.first()?;
        Some(ResolvedEscalationPolicy {
            policy_id: p.policy_id.clone(),
            policy_hash: p.policy_hash.clone(),
            first_tier_id: first.tier_id.clone(),
            first_tier_kind_raw: first.kind.clone(),
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snap(
        id: &str,
        stage: Option<&str>,
        agent: Option<&str>,
        bp: Option<&str>,
        enabled: bool,
    ) -> EscalationPolicySnapshot {
        EscalationPolicySnapshot {
            policy_id: id.into(),
            schema_version: SCHEMA_VERSION.into(),
            enabled_default: enabled,
            applies_to_stage_id: stage.map(String::from),
            applies_to_agent_id: agent.map(String::from),
            applies_to_backend_profile_id: bp.map(String::from),
            max_chain_attempts: 3,
            max_chain_wall_clock_seconds: 3600,
            triggers: vec!["contract_output_failure".into()],
            tiers: vec![crate::plan::EscalationTierSnapshot {
                tier_id: "t1".into(),
                kind: "pause".into(),
                backend_profile_id: None,
                max_attempts: None,
            }],
            policy_hash: format!("sha256:{}", "a".repeat(64)),
            digest_version: None,
            rollout_override_state: None,
        }
    }

    fn pick(p: &[EscalationPolicySnapshot], s: &str, a: &str, bp: Option<&str>) -> Option<String> {
        resolve_policy_for_agent(p, s, a, bp).map(|r| r.policy_id)
    }

    #[test]
    fn resolve_stage_only_wins_over_agent_only() {
        let p = [
            snap("agent_policy", None, Some("code_writer"), None, true),
            snap(
                "stage_policy",
                Some("state_implementation"),
                None,
                None,
                true,
            ),
        ];
        assert_eq!(
            pick(
                &p,
                "state_implementation",
                "code_writer",
                Some("claude_sonnet")
            )
            .as_deref(),
            Some("stage_policy")
        );
    }

    #[test]
    fn resolve_stage_only_wins_over_backend_profile_only() {
        let p = [
            snap("profile_policy", None, None, Some("claude_sonnet"), true),
            snap(
                "stage_policy",
                Some("state_implementation"),
                None,
                None,
                true,
            ),
        ];
        assert_eq!(
            pick(
                &p,
                "state_implementation",
                "code_writer",
                Some("claude_sonnet")
            )
            .as_deref(),
            Some("stage_policy")
        );
    }

    #[test]
    fn resolve_stage_plus_agent_wins_over_stage_only() {
        let p = [
            snap(
                "stage_only_policy",
                Some("state_implementation"),
                None,
                None,
                true,
            ),
            snap(
                "stage_agent_policy",
                Some("state_implementation"),
                Some("code_writer"),
                None,
                true,
            ),
        ];
        assert_eq!(
            pick(&p, "state_implementation", "code_writer", None).as_deref(),
            Some("stage_agent_policy")
        );
    }

    #[test]
    fn resolve_agent_only_wins_over_profile_only() {
        let p = [
            snap("profile_policy", None, None, Some("claude_sonnet"), true),
            snap("agent_policy", None, Some("code_writer"), None, true),
        ];
        assert_eq!(
            pick(&p, "state_impl", "code_writer", Some("claude_sonnet")).as_deref(),
            Some("agent_policy")
        );
    }

    #[test]
    fn resolve_returns_none_when_stage_does_not_match() {
        let p = [snap("stage_policy", Some("state_review"), None, None, true)];
        assert_eq!(pick(&p, "state_implementation", "code_writer", None), None);
    }

    #[test]
    fn resolve_returns_none_when_disabled() {
        let p = [snap(
            "disabled_policy",
            Some("state_implementation"),
            Some("code_writer"),
            None,
            false,
        )];
        assert_eq!(pick(&p, "state_implementation", "code_writer", None), None);
    }
}
