//! escalation_policy_v1 YAML parser and compile-time validation.
//!
//! Escalation policies declare an ordered retry/escalation chain for agent executions.
//! Policies are embedded in the agent catalog under `escalation_policies:`.
//!
//! Proposal requirements enforced here (Phase 0 compile validation):
//! - Unknown top-level fields fail compile (`deny_unknown_fields` on all structs).
//! - `schema_version` must equal `"escalation_policy_v1"`.
//! - Required fields: policy_id, schema_version, enabled_default, applies_to,
//!   max_chain_attempts, max_chain_wall_clock_seconds, triggers, tiers.
//! - `backend_profile` tier kind references must resolve in the catalog
//!   (`escalation_policy_unknown_backend_profile` pause reason on failure).
//! - `backend_profile` tier without `backend_profile_id` or `max_attempts` fails compile.
//! - `same_backend_retry` and `lead_mediation` tiers without `max_attempts` fail compile.
//! - Unknown tier kind strings fail compile.

use anyhow::{bail, Result};
use serde::{Deserialize, Serialize};

use crate::catalog::AgentCatalogFile;

pub const SCHEMA_VERSION: &str = "escalation_policy_v1";

/// Maximum payload_json size before the repository layer rejects the write (P058-SEC-L2).
/// This constant is the authoritative source; callers outside the db crate should import it.
pub const PAYLOAD_JSON_MAX_BYTES: usize = 64 * 1024; // 64 KiB

// ── Trigger vocabulary ─────────────────────────────────────────────────────────

/// Supported trigger vocabulary for escalation_policy_v1.
///
/// All variants are stored as raw snake_case strings on the wire for forward compatibility.
/// Unknown future trigger values pass through unchanged at runtime; the compile step
/// validates only what is declared in the YAML.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum EscalationTriggerYaml {
    RepeatedSameBlockerDigest,
    ContractOutputFailure,
    StaleNoOutput,
    ProviderQuotaExhausted,
    TransportFailure,
    LoopBudgetThreshold,
    /// Parsed but rejected at execution time — reserved per proposal non_goals.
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

// ── Binding selector ───────────────────────────────────────────────────────────

/// Binding selector — determines which agent executions this policy applies to.
///
/// At least one selector field must be set. Multiple selectors at equal specificity
/// on different policies targeting the same execution produce
/// `escalation_policy_ambiguous_at_compile`.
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

// ── Tier definition ────────────────────────────────────────────────────────────

/// A single tier in the ordered escalation chain.
///
/// `deny_unknown_fields` causes unknown YAML keys to fail compile rather than be silently
/// dropped — per proposal policy_schema.strictness: "unknown escalation fields fail compile".
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct EscalationTierYaml {
    pub tier_id: String,
    /// Kind: `same_backend_retry` | `backend_profile` | `lead_mediation` | `pause`
    pub kind: String,
    /// Required for `backend_profile` kind — the catalog backend_profile to escalate to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backend_profile_id: Option<String>,
    /// Max attempts for this tier. Required for all kinds except `pause`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_attempts: Option<u32>,
}

// ── Root policy document ───────────────────────────────────────────────────────

/// Root escalation_policy_v1 YAML document.
///
/// `deny_unknown_fields` enforces the proposal requirement: "unknown escalation fields fail compile".
/// All listed fields are required by the policy_schema.required_fields contract.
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

// ── Compile diagnostics ────────────────────────────────────────────────────────

/// Compile-time diagnostic produced when a policy fails validation against the catalog.
///
/// The `pause_reason_code` is a stable string from the proposal's pause_reason_catalog and is
/// safe to embed in operator-visible error surfaces.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EscalationCompileDiagnostic {
    pub policy_id: String,
    /// Stable pause reason code from proposal pause_reason_catalog.
    pub pause_reason_code: &'static str,
    pub detail: String,
}

// ── Parsing ────────────────────────────────────────────────────────────────────

/// Maximum YAML input size for a single escalation policy (P058-SEC-M1).
const POLICY_YAML_MAX_BYTES: usize = 64 * 1024; // 64 KiB
/// Maximum number of tiers per policy (P058-SEC-M1).
const POLICY_MAX_TIERS: usize = 32;
/// Maximum number of triggers per policy (P058-SEC-M1).
const POLICY_MAX_TRIGGERS: usize = 16;
/// Maximum identifier length for policy/tier/agent/profile IDs (P058-SEC-L1).
const POLICY_ID_MAX_LEN: usize = 64;

/// Validate that `s` is a safe identifier: 1-64 characters, ASCII alphanumeric plus `_.:-`.
/// P058-SEC-L1: compile diagnostics embed these identifiers verbatim in error strings.
fn is_safe_policy_identifier(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= POLICY_ID_MAX_LEN
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | ':' | '-'))
}

/// Parse a single escalation_policy_v1 YAML string.
///
/// Returns `Err` on:
/// - Input exceeding 64 KiB (P058-SEC-M1)
/// - Malformed YAML
/// - Unknown top-level or tier fields (`deny_unknown_fields`)
/// - Wrong `schema_version`
/// - Empty `tiers` or `triggers`
/// - Structural tier errors (missing `backend_profile_id`, `max_attempts`)
/// - Unknown tier `kind` values
pub fn parse_policy(yaml_str: &str) -> Result<EscalationPolicyYaml> {
    if yaml_str.len() > POLICY_YAML_MAX_BYTES {
        bail!(
            "escalation_policy_v1 input exceeds maximum size of {} bytes (got {}); \
             use a shorter policy document (P058-SEC-M1)",
            POLICY_YAML_MAX_BYTES,
            yaml_str.len()
        );
    }
    let policy: EscalationPolicyYaml = serde_yaml::from_str(yaml_str)
        .map_err(|e| anyhow::anyhow!("escalation_policy_v1 parse error: {e}"))?;
    validate_policy_structure(&policy)?;
    Ok(policy)
}

/// Validate the structural invariants of a single escalation policy.
/// Called by `parse_policy` (YAML path) and by `compile_escalation_policies`
/// (catalog path where policies are deserialized directly without parse_policy).
/// SEC-002: must be invoked on the catalog path before hash/freeze to prevent
/// structurally invalid policies (wrong schema_version, empty tiers/triggers, etc.)
/// from being persisted as frozen snapshots.
fn diag(
    policy_id: &str,
    pause_reason_code: &'static str,
    detail: String,
) -> EscalationCompileDiagnostic {
    EscalationCompileDiagnostic {
        policy_id: policy_id.to_string(),
        pause_reason_code,
        detail,
    }
}

pub fn validate_policy_structure(policy: &EscalationPolicyYaml) -> Result<()> {
    anyhow::ensure!(
        is_safe_policy_identifier(&policy.policy_id),
        "escalation_policy_v1: policy_id must be 1-{POLICY_ID_MAX_LEN} ASCII alphanumeric/_.:-characters; got value that fails identifier validation (P058-SEC-L1)"
    );
    anyhow::ensure!(
        policy.schema_version == SCHEMA_VERSION,
        "escalation_policy_v1 '{}': schema_version must be '{SCHEMA_VERSION}'; got '{}'",
        policy.policy_id,
        policy.schema_version
    );
    anyhow::ensure!(
        !policy.tiers.is_empty(),
        "escalation_policy_v1 '{}': tiers must not be empty",
        policy.policy_id
    );
    anyhow::ensure!(
        policy.tiers.len() <= POLICY_MAX_TIERS,
        "escalation_policy_v1 '{}': tiers must not exceed {POLICY_MAX_TIERS} entries; got {} (P058-SEC-M1)",
        policy.policy_id,
        policy.tiers.len()
    );
    anyhow::ensure!(
        !policy.triggers.is_empty(),
        "escalation_policy_v1 '{}': triggers must not be empty",
        policy.policy_id
    );
    anyhow::ensure!(
        policy.triggers.len() <= POLICY_MAX_TRIGGERS,
        "escalation_policy_v1 '{}': triggers must not exceed {POLICY_MAX_TRIGGERS} entries; got {} (P058-SEC-M1)",
        policy.policy_id,
        policy.triggers.len()
    );
    for (field, val) in [
        ("agent_id", &policy.applies_to.agent_id),
        ("backend_profile_id", &policy.applies_to.backend_profile_id),
        ("stage_id", &policy.applies_to.stage_id),
    ] {
        if let Some(id) = val {
            anyhow::ensure!(
                is_safe_policy_identifier(id),
                "escalation_policy_v1 '{}': applies_to.{field} must be 1-{POLICY_ID_MAX_LEN} ASCII alphanumeric/_.:-characters (P058-SEC-L1)",
                policy.policy_id
            );
        }
    }
    anyhow::ensure!(
        policy.applies_to.agent_id.is_some()
            || policy.applies_to.backend_profile_id.is_some()
            || policy.applies_to.stage_id.is_some(),
        "escalation_policy_v1 '{}': applies_to must set at least one of agent_id, backend_profile_id, or stage_id",
        policy.policy_id
    );
    anyhow::ensure!(
        !(policy.applies_to.agent_id.is_some() && policy.applies_to.backend_profile_id.is_some()),
        "escalation_policy_v1 '{}': applies_to combining agent_id and backend_profile_id is not a recognised binding pattern and will never be matched at runtime; use a single specificity axis or a recognised two-field combination (stage_id+agent_id or stage_id+backend_profile_id) (escalation_policy_ambiguous_at_compile)",
        policy.policy_id
    );
    for tier in &policy.tiers {
        validate_tier_structure(policy, tier)?;
    }
    Ok(())
}

fn validate_tier_structure(policy: &EscalationPolicyYaml, tier: &EscalationTierYaml) -> Result<()> {
    anyhow::ensure!(
        is_safe_policy_identifier(&tier.tier_id),
        "escalation_policy_v1 '{}': tier_id must be 1-{POLICY_ID_MAX_LEN} ASCII alphanumeric/_.:-characters; got value that fails identifier validation (P058-SEC-L1)",
        policy.policy_id
    );
    match tier.kind.as_str() {
        "backend_profile" => {
            let bp_id = tier.backend_profile_id.as_deref().ok_or_else(|| {
                anyhow::anyhow!(
                    "escalation_policy_v1 '{}' tier '{}': kind 'backend_profile' requires backend_profile_id",
                    policy.policy_id,
                    tier.tier_id
                )
            })?;
            anyhow::ensure!(
                is_safe_policy_identifier(bp_id),
                "escalation_policy_v1 '{}' tier '{}': backend_profile_id must be 1-{POLICY_ID_MAX_LEN} ASCII alphanumeric/_.:-characters (P058-SEC-L1)",
                policy.policy_id,
                tier.tier_id
            );
            anyhow::ensure!(
                tier.max_attempts.is_some(),
                "escalation_policy_v1 '{}' tier '{}': kind 'backend_profile' requires max_attempts",
                policy.policy_id,
                tier.tier_id
            );
        }
        "same_backend_retry" | "lead_mediation" => {
            anyhow::ensure!(
                tier.max_attempts.is_some(),
                "escalation_policy_v1 '{}' tier '{}': kind '{}' requires max_attempts",
                policy.policy_id,
                tier.tier_id,
                tier.kind
            );
        }
        "pause" => {}
        other => bail!(
            "escalation_policy_v1 '{}' tier '{}': unknown kind '{other}'; expected one of: same_backend_retry, backend_profile, lead_mediation, pause",
            policy.policy_id,
            tier.tier_id
        ),
    }
    Ok(())
}

pub fn validate_policies_against_catalog(
    catalog: &AgentCatalogFile,
) -> Vec<EscalationCompileDiagnostic> {
    let Some(policies) = catalog
        .escalation_policies
        .as_deref()
        .filter(|p| !p.is_empty())
    else {
        return Vec::new();
    };
    let has_profile = |id: &str| {
        catalog
            .backend_profiles
            .as_ref()
            .is_some_and(|bp| bp.contains_key(id))
    };
    let has_agent = |id: &str| {
        catalog
            .agents
            .as_deref()
            .is_some_and(|agents| agents.iter().any(|a| a.id == id))
    };
    let mut diagnostics = Vec::new();
    for policy in policies {
        if let Some(bp_id) = policy
            .applies_to
            .backend_profile_id
            .as_deref()
            .filter(|id| !has_profile(id))
        {
            diagnostics.push(diag(
                &policy.policy_id,
                "escalation_policy_unknown_backend_profile",
                format!(
                    "policy '{}' applies_to.backend_profile_id '{bp_id}' does not exist in catalog; the policy would compile but never match any agent execution at runtime",
                    policy.policy_id
                ),
            ));
        }
        if let Some(agent_id) = policy
            .applies_to
            .agent_id
            .as_deref()
            .filter(|id| !has_agent(id))
        {
            diagnostics.push(diag(
                &policy.policy_id,
                "escalation_policy_ambiguous_at_compile",
                format!(
                    "policy '{}' applies_to.agent_id '{agent_id}' does not exist in the agent catalog; the policy would compile but never match any agent execution at runtime",
                    policy.policy_id
                ),
            ));
        }
        for tier in &policy.tiers {
            if tier.kind == "backend_profile" {
                if let Some(bp_id) = tier
                    .backend_profile_id
                    .as_deref()
                    .filter(|id| !has_profile(id))
                {
                    diagnostics.push(diag(
                        &policy.policy_id,
                        "escalation_policy_unknown_backend_profile",
                        format!(
                            "policy '{}' tier '{}' references unknown backend_profile_id '{bp_id}'",
                            policy.policy_id, tier.tier_id
                        ),
                    ));
                }
            }
        }
    }
    diagnostics
}

pub fn validate_policies_for_ambiguous_bindings(
    policies: &[EscalationPolicyYaml],
    agent_to_profile: &std::collections::HashMap<&str, &str>,
) -> Vec<EscalationCompileDiagnostic> {
    use std::collections::HashMap;
    type BindingKey<'a> = (Option<&'a str>, Option<&'a str>, Option<&'a str>);
    let mut binding_map: HashMap<BindingKey<'_>, Vec<&str>> = HashMap::new();
    for p in policies {
        binding_map
            .entry((
                p.applies_to.agent_id.as_deref(),
                p.applies_to.backend_profile_id.as_deref(),
                p.applies_to.stage_id.as_deref(),
            ))
            .or_default()
            .push(&p.policy_id);
    }

    let mut diagnostics = Vec::new();
    for ((agent_id, bp_id, stage_id), policy_ids) in &binding_map {
        if policy_ids.len() > 1 {
            for &policy_id in policy_ids {
                let conflicting: Vec<&str> = policy_ids
                    .iter()
                    .copied()
                    .filter(|&p| p != policy_id)
                    .collect();
                diagnostics.push(diag(
                    policy_id,
                    "escalation_policy_ambiguous_at_compile",
                    format!(
                        "policy '{policy_id}' has the same applies_to binding (agent_id={agent_id:?}, backend_profile_id={bp_id:?}, stage_id={stage_id:?}) as: {}",
                        conflicting.join(", ")
                    ),
                ));
            }
        }
    }

    // Cross-axis ambiguity (unscoped and stage-scoped): agent_id vs backend_profile_id with matching stage_id.
    for ap in policies
        .iter()
        .filter(|p| p.applies_to.agent_id.is_some() && p.applies_to.backend_profile_id.is_none())
    {
        let agent_id = ap.applies_to.agent_id.as_deref().unwrap();
        let Some(&agent_profile) = agent_to_profile.get(agent_id) else {
            continue;
        };
        let stage = ap.applies_to.stage_id.as_deref();
        for pp in policies.iter().filter(|p| {
            p.applies_to.agent_id.is_none()
                && p.applies_to.backend_profile_id.as_deref() == Some(agent_profile)
                && p.applies_to.stage_id.as_deref() == stage
        }) {
            let (a_desc, p_desc, in_stage) = match stage {
                Some(s) => (
                    format!("stage_id={s:?}, agent_id={agent_id:?}"),
                    format!("stage_id={s:?}, backend_profile_id={agent_profile:?}"),
                    format!(" in stage '{s}'"),
                ),
                None => (
                    format!("agent_id={agent_id:?}"),
                    format!("backend_profile_id={agent_profile:?}"),
                    String::new(),
                ),
            };
            for (pid, d1, other, d2) in [
                (&ap.policy_id, &a_desc, &pp.policy_id, &p_desc),
                (&pp.policy_id, &p_desc, &ap.policy_id, &a_desc),
            ] {
                diagnostics.push(diag(
                    pid,
                    "escalation_policy_ambiguous_at_compile",
                    format!(
                        "policy '{pid}' ({d1}) and policy '{other}' ({d2}) have equal specificity and both match agent '{agent_id}' which uses profile '{agent_profile}'{in_stage}; declare deterministic precedence or use a single binding axis"
                    ),
                ));
            }
        }
    }
    diagnostics
}

pub fn validate_policies_for_unsafe_stage_bindings(
    policies: &[EscalationPolicyYaml],
    unsafe_stage_ids: &std::collections::HashSet<String>,
    unsafe_agent_ids: &std::collections::HashSet<String>,
    unsafe_backend_profile_ids: &std::collections::HashSet<String>,
) -> Vec<EscalationCompileDiagnostic> {
    let mut diagnostics = Vec::new();
    for policy in policies {
        for (selector, set, kind) in [
            (
                policy.applies_to.stage_id.as_deref(),
                unsafe_stage_ids,
                "side-effect/release stage",
            ),
            (
                policy.applies_to.agent_id.as_deref(),
                unsafe_agent_ids,
                "agent",
            ),
            (
                policy.applies_to.backend_profile_id.as_deref(),
                unsafe_backend_profile_ids,
                "backend_profile",
            ),
        ] {
            if let Some(id) = selector.filter(|id| set.contains(*id)) {
                let suffix = match kind {
                    "agent" => " which runs in a side-effect/release stage",
                    "backend_profile" => {
                        " which is used by an agent running in a side-effect/release stage"
                    }
                    _ => "",
                };
                diagnostics.push(diag(
                    &policy.policy_id,
                    "escalation_policy_unsafe_for_side_effect_stage",
                    format!(
                        "policy '{}' targets {kind} '{id}'{suffix}; auto-escalation on manual-gate and release stages is not permitted",
                        policy.policy_id
                    ),
                ));
            }
        }
    }
    diagnostics
}

pub fn validate_applies_to_stage_selectors(
    policies: &[EscalationPolicyYaml],
    all_stage_ids: &std::collections::HashSet<String>,
) -> Vec<EscalationCompileDiagnostic> {
    policies
        .iter()
        .filter_map(|p| {
            let stage_id = p.applies_to.stage_id.as_deref()?;
            (!all_stage_ids.contains(stage_id)).then(|| {
                diag(
                    &p.policy_id,
                    "escalation_policy_ambiguous_at_compile",
                    format!(
                        "policy '{}' applies_to.stage_id '{stage_id}' does not exist in the workflow states; the policy would compile but never match any agent execution at runtime",
                        p.policy_id
                    ),
                )
            })
        })
        .collect()
}

// ── Policy hashing ─────────────────────────────────────────────────────────────

/// Serialize a JSON value with object keys sorted alphabetically at every level.
/// Using sorted keys makes the hash deterministic regardless of YAML field order.
/// A re-exported YAML with different field order must produce the same hash.
fn sorted_key_json(value: &serde_json::Value) -> String {
    match value {
        serde_json::Value::Object(map) => {
            use std::collections::BTreeMap;
            let sorted: BTreeMap<&str, &serde_json::Value> =
                map.iter().map(|(k, v)| (k.as_str(), v)).collect();
            let inner: Vec<String> = sorted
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
        serde_json::Value::Array(arr) => {
            let inner: Vec<String> = arr.iter().map(sorted_key_json).collect();
            format!("[{}]", inner.join(","))
        }
        _ => serde_json::to_string(value).unwrap_or_else(|_| "null".to_string()),
    }
}

/// Compute SHA-256 of the canonical sorted-key JSON serialization of a policy.
/// Keys are sorted alphabetically at every level so that field order in the source
/// YAML cannot cause spurious hash differences on re-export.
/// Returns the hash prefixed with `"sha256:"` to match the project-wide hash format.
pub fn compute_policy_hash(policy: &EscalationPolicyYaml) -> Result<String> {
    use sha2::{Digest, Sha256};
    let value = serde_json::to_value(policy)
        .map_err(|e| anyhow::anyhow!("policy hash serialization failed: {e}"))?;
    let canonical = sorted_key_json(&value);
    let digest = Sha256::digest(canonical.as_bytes());
    Ok(format!("sha256:{digest:x}"))
}

// ── Runtime policy resolution ──────────────────────────────────────────────────

/// Resolution result from `resolve_policy_for_agent`.
#[derive(Debug, Clone)]
pub struct ResolvedEscalationPolicy {
    pub policy_id: String,
    pub policy_hash: String,
    pub first_tier_id: String,
    pub first_tier_kind_raw: String,
}

/// Resolve the best-matching escalation policy snapshot for a given agent execution.
///
/// Specificity ordering (most specific wins):
///   1. stage_id + agent_id (most specific)
///   2. stage_id + backend_profile_id
///   3. stage_id only  ← explicit stage binding outranks generic agent/profile bindings
///   4. agent_id only
///   5. backend_profile_id only
///
/// The approved binding contract (P058 architecture.binding_precedence) requires that an
/// explicit workflow-stage policy binding wins over a generic agent or profile binding.
/// stage_id-only (score 3) therefore outranks agent_id-only (score 2) and
/// backend_profile_id-only (score 1). SEC-HIGH-001 fix.
///
/// Returns `None` if no policy matches or the matched policy has `enabled_default = false`.
/// Callers may override with runtime_policy_overrides (Phase 2+); for Phase 1 only catalog
/// `enabled_default` is evaluated.
pub fn resolve_policy_for_agent(
    policies: &[crate::plan::EscalationPolicySnapshot],
    stage_id: &str,
    agent_id: &str,
    backend_profile_id: Option<&str>,
) -> Option<ResolvedEscalationPolicy> {
    // Ranked candidates: score higher = more specific.
    let mut best: Option<(u8, &crate::plan::EscalationPolicySnapshot)> = None;

    for policy in policies {
        if !policy.enabled_default {
            continue;
        }

        let score: u8 = match (
            policy.applies_to_stage_id.as_deref(),
            policy.applies_to_agent_id.as_deref(),
            policy.applies_to_backend_profile_id.as_deref(),
        ) {
            (Some(s), Some(a), None) if s == stage_id && a == agent_id => 5,
            (Some(s), None, Some(bp))
                if s == stage_id && backend_profile_id.map_or(false, |id| id == bp) =>
            {
                4
            }
            // stage_id-only outranks agent/profile-only per approved binding contract
            (Some(s), None, None) if s == stage_id => 3,
            (None, Some(a), None) if a == agent_id => 2,
            (None, None, Some(bp)) if backend_profile_id.map_or(false, |id| id == bp) => 1,
            _ => continue,
        };

        if best.map_or(true, |(prev_score, _)| score > prev_score) {
            best = Some((score, policy));
        }
    }

    best.and_then(|(_, policy)| {
        let first_tier = policy.tiers.first()?;
        Some(ResolvedEscalationPolicy {
            policy_id: policy.policy_id.clone(),
            policy_hash: policy.policy_hash.clone(),
            first_tier_id: first_tier.tier_id.clone(),
            first_tier_kind_raw: first_tier.kind.clone(),
        })
    })
}

// ── Tests ──────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    fn make_snapshot(
        policy_id: &str,
        stage_id: Option<&str>,
        agent_id: Option<&str>,
        bp_id: Option<&str>,
        enabled: bool,
    ) -> crate::plan::EscalationPolicySnapshot {
        crate::plan::EscalationPolicySnapshot {
            policy_id: policy_id.into(),
            schema_version: SCHEMA_VERSION.into(),
            enabled_default: enabled,
            applies_to_stage_id: stage_id.map(String::from),
            applies_to_agent_id: agent_id.map(String::from),
            applies_to_backend_profile_id: bp_id.map(String::from),
            max_chain_attempts: 3,
            max_chain_wall_clock_seconds: 3600,
            triggers: vec!["contract_output_failure".into()],
            tiers: vec![crate::plan::EscalationTierSnapshot {
                tier_id: "t1".into(),
                kind: "pause".into(),
                backend_profile_id: None,
                max_attempts: None,
            }],
            policy_hash: "sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
                .into(),
            digest_version: None,
            rollout_override_state: None,
        }
    }

    #[test]
    fn resolve_stage_only_wins_over_agent_only() {
        let policies = [
            make_snapshot("agent_policy", None, Some("code_writer"), None, true),
            make_snapshot(
                "stage_policy",
                Some("state_implementation"),
                None,
                None,
                true,
            ),
        ];
        assert_eq!(
            resolve_policy_for_agent(
                &policies,
                "state_implementation",
                "code_writer",
                Some("claude_sonnet")
            )
            .unwrap()
            .policy_id,
            "stage_policy"
        );
    }

    #[test]
    fn resolve_stage_only_wins_over_backend_profile_only() {
        let policies = [
            make_snapshot("profile_policy", None, None, Some("claude_sonnet"), true),
            make_snapshot(
                "stage_policy",
                Some("state_implementation"),
                None,
                None,
                true,
            ),
        ];
        assert_eq!(
            resolve_policy_for_agent(
                &policies,
                "state_implementation",
                "code_writer",
                Some("claude_sonnet")
            )
            .unwrap()
            .policy_id,
            "stage_policy"
        );
    }

    #[test]
    fn resolve_stage_plus_agent_wins_over_stage_only() {
        let policies = [
            make_snapshot(
                "stage_only_policy",
                Some("state_implementation"),
                None,
                None,
                true,
            ),
            make_snapshot(
                "stage_agent_policy",
                Some("state_implementation"),
                Some("code_writer"),
                None,
                true,
            ),
        ];
        assert_eq!(
            resolve_policy_for_agent(&policies, "state_implementation", "code_writer", None)
                .unwrap()
                .policy_id,
            "stage_agent_policy"
        );
    }

    #[test]
    fn resolve_agent_only_wins_over_profile_only() {
        let policies = [
            make_snapshot("profile_policy", None, None, Some("claude_sonnet"), true),
            make_snapshot("agent_policy", None, Some("code_writer"), None, true),
        ];
        assert_eq!(
            resolve_policy_for_agent(
                &policies,
                "state_impl",
                "code_writer",
                Some("claude_sonnet")
            )
            .unwrap()
            .policy_id,
            "agent_policy"
        );
    }

    #[test]
    fn resolve_returns_none_when_stage_does_not_match() {
        let policies = [make_snapshot(
            "stage_policy",
            Some("state_review"),
            None,
            None,
            true,
        )];
        assert!(
            resolve_policy_for_agent(&policies, "state_implementation", "code_writer", None)
                .is_none()
        );
    }

    #[test]
    fn resolve_returns_none_when_disabled() {
        let policies = [make_snapshot(
            "disabled_policy",
            Some("state_implementation"),
            Some("code_writer"),
            None,
            false,
        )];
        assert!(
            resolve_policy_for_agent(&policies, "state_implementation", "code_writer", None)
                .is_none()
        );
    }
}
