//! P058 compile-time contracts. Engine/DB tests own durable execution and recovery.
use std::collections::{HashMap, HashSet};
use workflow::catalog::{AgentCatalogFile, AgentEntry, BackendProfile};
use workflow::escalation_policy::*;

const MINIMAL: &str = r#"
policy_id: test_policy
schema_version: escalation_policy_v1
enabled_default: false
applies_to:
  agent_id: code_writer
max_chain_attempts: 3
max_chain_wall_clock_seconds: 3600
triggers:
  - contract_output_failure
tiers:
  - tier_id: primary_retry
    kind: same_backend_retry
    max_attempts: 2
  - tier_id: human_pause
    kind: pause
"#;

fn policy(id: &str, applies_to: AppliesToYaml) -> EscalationPolicyYaml {
    EscalationPolicyYaml {
        policy_id: id.into(),
        applies_to,
        ..parse_policy(MINIMAL).expect("valid policy fixture")
    }
}

fn binding(agent: Option<&str>, profile: Option<&str>, stage: Option<&str>) -> AppliesToYaml {
    AppliesToYaml {
        agent_id: agent.map(str::to_owned),
        backend_profile_id: profile.map(str::to_owned),
        stage_id: stage.map(str::to_owned),
    }
}

fn tier(id: &str, kind: &str, profile: Option<&str>, attempts: Option<u32>) -> EscalationTierYaml {
    EscalationTierYaml {
        tier_id: id.into(),
        kind: kind.into(),
        backend_profile_id: profile.map(str::to_owned),
        max_attempts: attempts,
    }
}

fn agent(id: &str) -> AgentEntry {
    serde_yaml::from_str(&format!("id: {id}\nbackend_profile: claude_sonnet\n")).unwrap()
}

fn catalog(
    policies: Option<Vec<EscalationPolicyYaml>>,
    profiles: &[&str],
    agents: &[&str],
) -> AgentCatalogFile {
    let mut cat: AgentCatalogFile = serde_yaml::from_str("{}").unwrap();
    cat.backend_profiles = Some(
        profiles
            .iter()
            .map(|id| {
                (
                    (*id).into(),
                    serde_yaml::from_str::<BackendProfile>("provider: claude").unwrap(),
                )
            })
            .collect(),
    );
    cat.agents = Some(agents.iter().map(|id| agent(id)).collect());
    cat.escalation_policies = policies;
    cat
}

#[test]
fn p058_minimal_policy_preserves_defaults_and_tier_shape() {
    let p = parse_policy(MINIMAL).unwrap();
    assert_eq!(
        (
            p.policy_id.as_str(),
            p.schema_version.as_str(),
            p.enabled_default
        ),
        ("test_policy", "escalation_policy_v1", false)
    );
    assert_eq!(p.applies_to.agent_id.as_deref(), Some("code_writer"));
    assert_eq!(
        (
            p.max_chain_attempts,
            p.max_chain_wall_clock_seconds,
            p.tiers.len()
        ),
        (3, 3600, 2)
    );
    assert_eq!(
        (p.tiers[0].max_attempts, p.tiers[1].kind.as_str()),
        (Some(2), "pause")
    );
}

#[test]
fn p058_policy_parse_rejects_unknown_fields_at_each_closed_level() {
    assert!(parse_policy(MINIMAL).is_ok());
    for (before, after) in [
        (
            "enabled_default: false",
            "enabled_default: true\nunknown_extra_field: this_should_fail",
        ),
        (
            "enabled_default: false",
            "enabled_default: false\nunknown_key_that_should_fail: yes",
        ),
        (
            "    max_attempts: 2",
            "    max_attempts: 2\n    unknown_tier_key: bad",
        ),
        (
            "    max_attempts: 2",
            "    max_attempts: 2\n    extra_tier_field: not_allowed",
        ),
        (
            "  agent_id: code_writer",
            "  agent_id: code_writer\n  unknown_selector: not_allowed",
        ),
    ] {
        let yaml = MINIMAL.replacen(before, after, 1);
        assert_ne!(yaml, MINIMAL, "{before}");
        let err = parse_policy(&yaml).unwrap_err().to_string();
        assert!(
            err.contains("unknown") || err.contains("parse error"),
            "{after}: {err}"
        );
    }
}

#[test]
fn p058_policy_parse_and_direct_structure_reject_invalid_contract_fields() {
    for schema in [
        "escalation_policy_v2_future",
        "escalation_policy_v99_future",
        "wrong_version",
    ] {
        assert!(
            parse_policy(&MINIMAL.replace("escalation_policy_v1", schema))
                .unwrap_err()
                .to_string()
                .contains("schema_version")
        );
        let mut p = parse_policy(MINIMAL).unwrap();
        p.schema_version = schema.into();
        assert!(validate_policy_structure(&p)
            .unwrap_err()
            .to_string()
            .contains("schema_version"));
    }
    let before_tiers = MINIMAL.split("\ntiers:").next().unwrap();
    for (yaml, expected) in [
        (format!("{before_tiers}\ntiers: []\n"), "tiers"),
        (
            MINIMAL.replace("triggers:\n  - contract_output_failure", "triggers: []"),
            "triggers",
        ),
        (
            MINIMAL.replace("applies_to:\n  agent_id: code_writer", "applies_to: {}"),
            "applies_to",
        ),
    ] {
        assert!(
            parse_policy(&yaml)
                .unwrap_err()
                .to_string()
                .contains(expected),
            "{expected}"
        );
    }
    for (kind, remove_attempts, expected) in [
        ("backend_profile", false, "backend_profile_id"),
        ("same_backend_retry", true, "max_attempts"),
        ("lead_mediation", true, "max_attempts"),
        ("future_unknown_kind_v99", false, "unknown kind"),
        ("future_tier_kind_v99", false, "unknown kind"),
        ("totally_unknown_kind_v99", false, "unknown kind"),
    ] {
        let mut yaml = MINIMAL.replacen("kind: same_backend_retry", &format!("kind: {kind}"), 1);
        if remove_attempts {
            yaml = yaml.replacen("    max_attempts: 2\n", "", 1);
        }
        assert!(
            parse_policy(&yaml)
                .unwrap_err()
                .to_string()
                .contains(expected),
            "{kind}"
        );
    }
    let base = parse_policy(MINIMAL).unwrap();
    validate_policy_structure(&base).unwrap();
    let mutations: &[(&str, fn(&mut EscalationPolicyYaml))] = &[
        ("tiers", |p| p.tiers.clear()),
        ("triggers", |p| p.triggers.clear()),
        ("applies_to", |p| p.applies_to = binding(None, None, None)),
        ("unknown kind", |p| {
            p.tiers = vec![tier("bad_tier", "totally_unknown_kind_v99", None, Some(1))]
        }),
        ("backend_profile_id", |p| {
            p.tiers = vec![tier("bp_tier", "backend_profile", None, Some(1))]
        }),
        ("max_attempts", |p| {
            p.tiers = vec![tier("retry_tier", "same_backend_retry", None, None)]
        }),
    ];
    for (expected, mutate) in mutations {
        let mut p = base.clone();
        mutate(&mut p);
        assert!(
            validate_policy_structure(&p)
                .unwrap_err()
                .to_string()
                .contains(expected),
            "{expected}"
        );
    }
}

#[test]
fn p058_policy_hash_is_deterministic_prefixed_and_sensitive_to_identity() {
    let mut p = parse_policy(MINIMAL).unwrap();
    let hash = compute_policy_hash(&p).unwrap();
    assert_eq!(hash, compute_policy_hash(&p).unwrap());
    assert!(hash.starts_with("sha256:") && hash.len() == 71);
    p.policy_id = "policy_a".into();
    let first = compute_policy_hash(&p).unwrap();
    p.policy_id = "policy_b".into();
    assert_ne!(first, compute_policy_hash(&p).unwrap());
}

#[test]
fn p058_catalog_profile_and_agent_bindings_report_exact_missing_selectors() {
    for enabled in [false, true] {
        for missing in ["missing_profile", "nonexistent_profile"] {
            let mut p = policy("test", binding(None, Some("existing_profile"), None));
            p.enabled_default = enabled;
            p.tiers = vec![tier("t1", "backend_profile", Some(missing), Some(1))];
            let diags = validate_policies_against_catalog(&catalog(
                Some(vec![p]),
                &["existing_profile"],
                &[],
            ));
            assert_eq!(
                (diags.len(), diags[0].pause_reason_code),
                (1, "escalation_policy_unknown_backend_profile")
            );
            assert!(diags[0].detail.contains(missing));
        }
        let mut ok_p = policy("known_tier", binding(None, Some("claude_frontier"), None));
        ok_p.enabled_default = enabled;
        ok_p.tiers = vec![tier(
            "t1",
            "backend_profile",
            Some("claude_frontier"),
            Some(1),
        )];
        assert!(validate_policies_against_catalog(&catalog(
            Some(vec![ok_p]),
            &["claude_frontier"],
            &[]
        ))
        .is_empty());

        for (profile, expect_err) in [
            ("nonexistent_applies_to_profile", true),
            ("known_profile", false),
        ] {
            let mut p = policy("selector", binding(None, Some(profile), None));
            p.enabled_default = enabled;
            p.tiers = vec![tier("t1", "pause", None, None)];
            let diags = validate_policies_against_catalog(&catalog(
                Some(vec![p]),
                &["known_profile", "some_other_profile"],
                &[],
            ));
            assert_eq!(diags.len(), usize::from(expect_err));
            if expect_err {
                assert_eq!(
                    diags[0].pause_reason_code,
                    "escalation_policy_unknown_backend_profile"
                );
                assert!(
                    diags[0].detail.contains("applies_to.backend_profile_id")
                        && diags[0].detail.contains(profile)
                );
            }
        }
        for selected in ["code_wrter", "code_wrter_typo", "code_writer"] {
            let mut p = policy("agent_selector", binding(Some(selected), None, None));
            p.enabled_default = enabled;
            p.tiers = vec![tier("t1", "pause", None, None)];
            let diags =
                validate_policies_against_catalog(&catalog(Some(vec![p]), &[], &["code_writer"]));
            let expect_err = selected != "code_writer";
            assert_eq!(diags.len(), usize::from(expect_err));
            if expect_err {
                assert_eq!(
                    diags[0].pause_reason_code,
                    "escalation_policy_ambiguous_at_compile"
                );
                assert!(
                    diags[0].detail.contains("applies_to.agent_id")
                        && diags[0].detail.contains(selected)
                );
            }
        }
    }
    for policies in [None, Some(Vec::new())] {
        assert!(validate_policies_against_catalog(&catalog(policies, &[], &[])).is_empty());
    }
}

#[test]
fn p058_known_and_unknown_stage_selectors_are_validated_without_rejecting_unscoped_policies() {
    let known = HashSet::from([
        "state_implementation".into(),
        "state_review".into(),
        "state_start".into(),
    ]);
    for (selected, expect_err) in [
        ("state_999_nonexistent", true),
        ("state_implementaton_typo", true),
        ("state_implementation", false),
    ] {
        for trigger in [
            EscalationTriggerYaml::ContractOutputFailure,
            EscalationTriggerYaml::StaleNoOutput,
        ] {
            let mut p = policy("stage_selector", binding(None, None, Some(selected)));
            p.triggers = vec![trigger];
            p.tiers = vec![tier("t1", "pause", None, None)];
            let diags = validate_applies_to_stage_selectors(&[p], &known);
            assert_eq!(diags.len(), usize::from(expect_err));
            if expect_err {
                assert_eq!(
                    diags[0].pause_reason_code,
                    "escalation_policy_ambiguous_at_compile"
                );
                assert!(diags[0].detail.contains(selected));
            }
        }
    }
    let p = policy(
        "no_stage_selector",
        binding(None, Some("some_profile"), None),
    );
    assert!(validate_applies_to_stage_selectors(&[p], &HashSet::new()).is_empty());
}

#[test]
fn p058_recognized_selector_combinations_parse_and_invalid_combinations_fail() {
    for selectors in [
        "  agent_id: code_writer\n  backend_profile_id: claude_builder",
        "  stage_id: state_impl\n  agent_id: code_writer\n  backend_profile_id: claude_builder",
    ] {
        let err = parse_policy(&MINIMAL.replace("  agent_id: code_writer", selectors))
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("agent_id and backend_profile_id")
                || err.contains("recognised binding pattern")
                || err.contains("recognized binding pattern"),
            "{err}"
        );
    }
    for selectors in [
        "  stage_id: state_impl\n  agent_id: code_writer",
        "  stage_id: state_impl\n  backend_profile_id: claude_builder",
    ] {
        parse_policy(&MINIMAL.replace("  agent_id: code_writer", selectors)).unwrap();
    }
}

#[test]
fn p058_ambiguity_detects_same_axis_cross_axis_and_stage_scoped_overlap() {
    let map = HashMap::from([("code_writer", "claude_builder")]);
    for (first, second, ambiguous) in [
        (
            binding(Some("code_writer"), None, None),
            binding(Some("code_writer"), None, None),
            true,
        ),
        (
            binding(Some("code_writer"), None, None),
            binding(Some("reviewer"), None, None),
            false,
        ),
        (
            binding(Some("code_writer"), None, None),
            binding(None, Some("claude_builder"), None),
            true,
        ),
        (
            binding(Some("code_writer"), None, None),
            binding(None, Some("some_other_profile"), None),
            false,
        ),
        (
            binding(Some("code_writer"), None, Some("state_3")),
            binding(None, Some("claude_builder"), Some("state_3")),
            true,
        ),
        (
            binding(Some("code_writer"), None, Some("state_3")),
            binding(None, Some("claude_builder"), Some("state_5")),
            false,
        ),
    ] {
        let diags = validate_policies_for_ambiguous_bindings(
            &[policy("policy_a", first), policy("policy_b", second)],
            &map,
        );
        if ambiguous {
            assert!(!diags.is_empty());
            assert!(diags
                .iter()
                .all(|d| d.pause_reason_code == "escalation_policy_ambiguous_at_compile"));
            assert_eq!(
                diags
                    .iter()
                    .map(|d| d.policy_id.as_str())
                    .collect::<HashSet<_>>(),
                HashSet::from(["policy_a", "policy_b"])
            );
        } else {
            assert!(diags.is_empty(), "{diags:?}");
        }
    }
}

#[test]
fn p058_unsafe_bindings_cover_stage_agent_profile_and_safe_agent_paths() {
    let as_set = |vs: &[&str]| vs.iter().map(|v| (*v).to_owned()).collect();
    for (selector, stages, agents, profiles, rejected) in [
        (
            binding(None, None, Some("state_11_manual_release")),
            &["state_11_manual_release"][..],
            &[][..],
            &[][..],
            Some("state_11_manual_release"),
        ),
        (
            binding(Some("code_writer"), None, None),
            &["state_11_manual_release"][..],
            &["release_agent"][..],
            &[][..],
            None,
        ),
        (
            binding(Some("release_agent"), None, None),
            &[][..],
            &["release_agent"][..],
            &[][..],
            Some("release_agent"),
        ),
        (
            binding(None, Some("release_backend_profile"), None),
            &[][..],
            &[][..],
            &["release_backend_profile"][..],
            Some("release_backend_profile"),
        ),
    ] {
        let diags = validate_policies_for_unsafe_stage_bindings(
            &[policy("bound_policy", selector)],
            &as_set(stages),
            &as_set(agents),
            &as_set(profiles),
        );
        assert_eq!(diags.len(), usize::from(rejected.is_some()));
        if let Some(val) = rejected {
            assert_eq!(
                (diags[0].pause_reason_code, diags[0].policy_id.as_str()),
                (
                    "escalation_policy_unsafe_for_side_effect_stage",
                    "bound_policy"
                )
            );
            assert!(diags[0].detail.contains(val));
        }
    }
}

#[test]
fn p058_trigger_wire_vocabulary_roundtrips_all_seven_values() {
    use EscalationTriggerYaml::*;
    for (trigger, raw) in [
        (RepeatedSameBlockerDigest, "repeated_same_blocker_digest"),
        (ContractOutputFailure, "contract_output_failure"),
        (StaleNoOutput, "stale_no_output"),
        (ProviderQuotaExhausted, "provider_quota_exhausted"),
        (TransportFailure, "transport_failure"),
        (LoopBudgetThreshold, "loop_budget_threshold"),
        (
            OperatorForcedReservedRejected,
            "operator_forced_reserved_rejected",
        ),
    ] {
        assert_eq!(trigger.as_raw_str(), raw);
        let json = serde_json::to_string(&trigger).unwrap();
        assert_eq!(json, format!("\"{raw}\""));
        assert_eq!(
            serde_json::from_str::<EscalationTriggerYaml>(&json)
                .unwrap()
                .as_raw_str(),
            raw
        );
    }
}

#[test]
fn p058_policy_parse_full_proposal_example() {
    let p = parse_policy(r#"{
        policy_id: code_writer_default_escalation, schema_version: escalation_policy_v1, enabled_default: false,
        applies_to: {agent_id: code_writer}, max_chain_attempts: 6, max_chain_wall_clock_seconds: 7200,
        triggers: [repeated_same_blocker_digest, contract_output_failure, stale_no_output, provider_quota_exhausted, transport_failure, loop_budget_threshold],
        tiers: [
            {tier_id: primary_retry, kind: same_backend_retry, max_attempts: 2},
            {tier_id: frontier_profile, kind: backend_profile, backend_profile_id: claude_builder_frontier, max_attempts: 1},
            {tier_id: codex_profile, kind: backend_profile, backend_profile_id: codex_implementer_high, max_attempts: 1},
            {tier_id: lead_review, kind: lead_mediation, max_attempts: 1},
            {tier_id: human_pause, kind: pause}
        ]
    }"#).unwrap();
    assert_eq!(
        (
            p.policy_id.as_str(),
            p.schema_version.as_str(),
            p.enabled_default
        ),
        ("code_writer_default_escalation", SCHEMA_VERSION, false)
    );
    assert_eq!(p.applies_to.agent_id.as_deref(), Some("code_writer"));
    assert_eq!(
        (
            p.max_chain_attempts,
            p.max_chain_wall_clock_seconds,
            p.triggers.len(),
            p.tiers.len()
        ),
        (6, 7200, 6, 5)
    );
    assert_eq!(
        (p.tiers[0].kind.as_str(), p.tiers[0].max_attempts),
        ("same_backend_retry", Some(2))
    );
    assert_eq!(
        (
            p.tiers[1].kind.as_str(),
            p.tiers[1].backend_profile_id.as_deref()
        ),
        ("backend_profile", Some("claude_builder_frontier"))
    );
    assert_eq!(
        (p.tiers[4].kind.as_str(), p.tiers[4].max_attempts),
        ("pause", None)
    );
}

#[test]
fn p058_catalog_file_deserializes_escalation_policies_section() {
    let cat: AgentCatalogFile = serde_yaml::from_str(r#"
backend_profiles: {claude_sonnet: {provider: claude, model: claude-sonnet-4-6}}
escalation_policies:
  - {policy_id: code_writer_default_escalation, schema_version: escalation_policy_v1, enabled_default: false, applies_to: {agent_id: code_writer}, max_chain_attempts: 6, max_chain_wall_clock_seconds: 7200, triggers: [contract_output_failure], tiers: [{tier_id: primary_retry, kind: same_backend_retry, max_attempts: 2}, {tier_id: human_pause, kind: pause}]}
"#).unwrap();
    let policies = cat.escalation_policies.as_ref().unwrap();
    assert_eq!(
        (
            policies.len(),
            policies[0].policy_id.as_str(),
            policies[0].tiers.len()
        ),
        (1, "code_writer_default_escalation", 2)
    );
}

#[test]
fn p058_catalog_file_without_escalation_policies_is_backward_compatible() {
    let cat: AgentCatalogFile =
        serde_yaml::from_str("backend_profiles: {claude_sonnet: {provider: claude}}").unwrap();
    assert!(cat.escalation_policies.is_none());
}

#[test]
fn p058_escalation_policy_snapshot_round_trips_through_json() {
    use workflow::plan::{EscalationPolicySnapshot, EscalationTierSnapshot};
    let snap = EscalationPolicySnapshot {
        policy_id: "test_policy".into(),
        schema_version: "escalation_policy_v1".into(),
        enabled_default: false,
        applies_to_agent_id: Some("code_writer".into()),
        applies_to_backend_profile_id: None,
        applies_to_stage_id: None,
        max_chain_attempts: 6,
        max_chain_wall_clock_seconds: 7200,
        triggers: vec!["contract_output_failure".into(), "stale_no_output".into()],
        tiers: vec![
            EscalationTierSnapshot {
                tier_id: "primary_retry".into(),
                kind: "same_backend_retry".into(),
                backend_profile_id: None,
                max_attempts: Some(2),
            },
            EscalationTierSnapshot {
                tier_id: "human_pause".into(),
                kind: "pause".into(),
                backend_profile_id: None,
                max_attempts: None,
            },
        ],
        policy_hash: "sha256:abc123def456".into(),
        digest_version: Some("escalation_blocker_digest_v1".into()),
        rollout_override_state: None,
    };
    let decoded: EscalationPolicySnapshot =
        serde_json::from_str(&serde_json::to_string(&snap).unwrap()).unwrap();
    assert_eq!(
        (
            decoded.policy_id.as_str(),
            decoded.tiers.len(),
            decoded.triggers.len(),
            decoded.policy_hash.as_str()
        ),
        ("test_policy", 2, 2, "sha256:abc123def456")
    );
    assert_eq!(
        (
            decoded.digest_version.as_deref(),
            decoded.rollout_override_state
        ),
        (Some("escalation_blocker_digest_v1"), None)
    );
}

#[test]
fn p058_sec_001_unsafe_for_escalation_rejects_non_compute_types() {
    use workflow::definition::WorkflowState;
    let make_state = |state_type: Option<&str>, approval: Option<&str>| WorkflowState {
        label: "test".into(),
        state_type: state_type.map(String::from),
        owner: "agent".into(),
        approval: approval.map(String::from),
        approval_policy: None,
        run: None,
        run_after_approval: None,
        loop_config: None,
        transitions: None,
        degraded_output_policy: None,
    };
    for st in [None, Some("start"), Some("end")] {
        assert!(!make_state(st, None).is_unsafe_for_escalation(), "{st:?}");
    }
    for (st, app) in [
        (Some("manual_gate"), None),
        (None, Some("required")),
        (Some("release"), None),
        (Some("side_effect"), None),
        (Some("publish"), None),
        (Some("unknown_future_type"), None),
    ] {
        assert!(
            make_state(st, app).is_unsafe_for_escalation(),
            "{st:?}/{app:?}"
        );
    }
}
