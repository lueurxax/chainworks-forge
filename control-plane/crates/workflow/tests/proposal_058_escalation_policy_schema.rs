//! P058 compile-time contracts. Engine/DB tests own durable execution and recovery.
use std::collections::{HashMap, HashSet};
use workflow::catalog::{AgentCatalogFile, AgentEntry, BackendProfile};
use workflow::escalation_policy::*;

const MINIMAL: &str = "policy_id: test_policy\nschema_version: escalation_policy_v1\nenabled_default: false\napplies_to:\n  agent_id: code_writer\nmax_chain_attempts: 3\nmax_chain_wall_clock_seconds: 3600\ntriggers:\n  - contract_output_failure\ntiers:\n  - tier_id: primary_retry\n    kind: same_backend_retry\n    max_attempts: 2\n  - {tier_id: human_pause, kind: pause}\n";

fn policy(id: &str, applies_to: AppliesToYaml) -> EscalationPolicyYaml {
    EscalationPolicyYaml {
        policy_id: id.into(),
        applies_to,
        ..parse_policy(MINIMAL).unwrap()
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

fn catalog(
    policies: Option<Vec<EscalationPolicyYaml>>,
    profiles: &[&str],
    agents: &[&str],
) -> AgentCatalogFile {
    let mut cat: AgentCatalogFile = serde_yaml::from_str("{}").unwrap();
    let bps = profiles.iter().map(|id| {
        (
            (*id).into(),
            serde_yaml::from_str::<BackendProfile>("provider: claude").unwrap(),
        )
    });
    cat.backend_profiles = Some(bps.collect());
    let ags = agents.iter().map(|id| {
        serde_yaml::from_str::<AgentEntry>(&format!("id: {id}\nbackend_profile: claude_sonnet\n"))
            .unwrap()
    });
    cat.agents = Some(ags.collect());
    cat.escalation_policies = policies;
    cat
}

fn assert_parse_err(yaml: &str, needle: &str) {
    let err = parse_policy(yaml).unwrap_err().to_string();
    assert!(err.contains(needle), "expected {needle:?} in: {err}");
}

fn assert_one_diag(d: &[EscalationCompileDiagnostic], code: &str, needles: &[&str]) {
    assert_eq!((d.len(), d[0].pause_reason_code), (1, code));
    for &n in needles {
        assert!(d[0].detail.contains(n), "missing {n:?} in: {}", d[0].detail);
    }
}

#[test]
fn p058_minimal_policy_preserves_defaults_and_tier_shape() {
    let p = parse_policy(MINIMAL).unwrap();
    assert_eq!(p.policy_id, "test_policy");
    assert_eq!(p.schema_version, SCHEMA_VERSION);
    assert!(!p.enabled_default);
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
        assert_parse_err(
            &MINIMAL.replace("escalation_policy_v1", schema),
            "schema_version",
        );
        let mut p = parse_policy(MINIMAL).unwrap();
        p.schema_version = schema.into();
        let err = validate_policy_structure(&p).unwrap_err().to_string();
        assert!(err.contains("schema_version"), "{err}");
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
        assert_parse_err(&yaml, expected);
    }
    for (kind, drop_attempts, expected) in [
        ("backend_profile", false, "backend_profile_id"),
        ("same_backend_retry", true, "max_attempts"),
        ("lead_mediation", true, "max_attempts"),
        ("future_unknown_kind_v99", false, "unknown kind"),
        ("future_tier_kind_v99", false, "unknown kind"),
        ("totally_unknown_kind_v99", false, "unknown kind"),
    ] {
        let mut yaml = MINIMAL.replacen("kind: same_backend_retry", &format!("kind: {kind}"), 1);
        if drop_attempts {
            yaml = yaml.replacen("    max_attempts: 2\n", "", 1);
        }
        assert_parse_err(&yaml, expected);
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
    for &(expected, mutate) in mutations {
        let mut p = base.clone();
        mutate(&mut p);
        let err = validate_policy_structure(&p).unwrap_err().to_string();
        assert!(err.contains(expected), "{expected}: {err}");
    }
}

#[test]
fn p058_policy_hash_is_deterministic_prefixed_and_sensitive_to_identity() {
    let mut p = parse_policy(MINIMAL).unwrap();
    let h = compute_policy_hash(&p).unwrap();
    assert_eq!(h, compute_policy_hash(&p).unwrap());
    assert!(h.starts_with("sha256:") && h.len() == 71);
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
            let d = validate_policies_against_catalog(&catalog(
                Some(vec![p]),
                &["existing_profile"],
                &[],
            ));
            assert_one_diag(&d, "escalation_policy_unknown_backend_profile", &[missing]);
        }
        let mut ok_p = policy("known_tier", binding(None, Some("claude_frontier"), None));
        ok_p.enabled_default = enabled;
        ok_p.tiers = vec![tier(
            "t1",
            "backend_profile",
            Some("claude_frontier"),
            Some(1),
        )];
        let cat = catalog(Some(vec![ok_p]), &["claude_frontier"], &[]);
        assert!(validate_policies_against_catalog(&cat).is_empty());

        for (prof, err) in [
            ("nonexistent_applies_to_profile", true),
            ("known_profile", false),
        ] {
            let mut p = policy("selector", binding(None, Some(prof), None));
            p.enabled_default = enabled;
            p.tiers = vec![tier("t1", "pause", None, None)];
            let cat = catalog(Some(vec![p]), &["known_profile", "some_other_profile"], &[]);
            let d = validate_policies_against_catalog(&cat);
            if err {
                assert_one_diag(
                    &d,
                    "escalation_policy_unknown_backend_profile",
                    &["applies_to.backend_profile_id", prof],
                );
            } else {
                assert!(d.is_empty());
            }
        }
        for sel in ["code_wrter", "code_wrter_typo", "code_writer"] {
            let mut p = policy("agent_selector", binding(Some(sel), None, None));
            p.enabled_default = enabled;
            p.tiers = vec![tier("t1", "pause", None, None)];
            let d =
                validate_policies_against_catalog(&catalog(Some(vec![p]), &[], &["code_writer"]));
            if sel != "code_writer" {
                assert_one_diag(
                    &d,
                    "escalation_policy_ambiguous_at_compile",
                    &["applies_to.agent_id", sel],
                );
            } else {
                assert!(d.is_empty());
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
    let cases = [
        ("state_999_nonexistent", true),
        ("state_implementaton_typo", true),
        ("state_implementation", false),
    ];
    for (sel, err) in cases {
        for trigger in [
            EscalationTriggerYaml::ContractOutputFailure,
            EscalationTriggerYaml::StaleNoOutput,
        ] {
            let mut p = policy("stage_selector", binding(None, None, Some(sel)));
            p.triggers = vec![trigger];
            p.tiers = vec![tier("t1", "pause", None, None)];
            let d = validate_applies_to_stage_selectors(&[p], &known);
            if err {
                assert_one_diag(&d, "escalation_policy_ambiguous_at_compile", &[sel]);
            } else {
                assert!(d.is_empty());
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
        let yaml = MINIMAL.replace("  agent_id: code_writer", selectors);
        let err = parse_policy(&yaml).unwrap_err().to_string();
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
    let cases = [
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
    ];
    for (first, second, ambiguous) in cases {
        let ps = [policy("policy_a", first), policy("policy_b", second)];
        let d = validate_policies_for_ambiguous_bindings(&ps, &map);
        if ambiguous {
            assert!(!d.is_empty());
            assert!(d
                .iter()
                .all(|x| x.pause_reason_code == "escalation_policy_ambiguous_at_compile"));
            let ids: HashSet<_> = d.iter().map(|x| x.policy_id.as_str()).collect();
            assert_eq!(ids, HashSet::from(["policy_a", "policy_b"]));
        } else {
            assert!(d.is_empty(), "{d:?}");
        }
    }
}

#[test]
fn p058_unsafe_bindings_cover_stage_agent_profile_and_safe_agent_paths() {
    let set = |vs: &[&str]| vs.iter().map(|v| (*v).to_owned()).collect();
    let cases: [(AppliesToYaml, &[&str], &[&str], &[&str], Option<&str>); 4] = [
        (
            binding(None, None, Some("state_11_manual_release")),
            &["state_11_manual_release"],
            &[],
            &[],
            Some("state_11_manual_release"),
        ),
        (
            binding(Some("code_writer"), None, None),
            &["state_11_manual_release"],
            &["release_agent"],
            &[],
            None,
        ),
        (
            binding(Some("release_agent"), None, None),
            &[],
            &["release_agent"],
            &[],
            Some("release_agent"),
        ),
        (
            binding(None, Some("release_backend_profile"), None),
            &[],
            &[],
            &["release_backend_profile"],
            Some("release_backend_profile"),
        ),
    ];
    for (sel, stages, agents, profiles, rejected) in cases {
        let ps = [policy("bound_policy", sel)];
        let d = validate_policies_for_unsafe_stage_bindings(
            &ps,
            &set(stages),
            &set(agents),
            &set(profiles),
        );
        if let Some(val) = rejected {
            assert_one_diag(&d, "escalation_policy_unsafe_for_side_effect_stage", &[val]);
            assert_eq!(d[0].policy_id, "bound_policy");
        } else {
            assert!(d.is_empty());
        }
    }
}

#[test]
fn p058_trigger_wire_vocabulary_roundtrips_all_seven_values() {
    use EscalationTriggerYaml::*;
    for (t, raw) in [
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
        assert_eq!(t.as_raw_str(), raw);
        let json = serde_json::to_string(&t).unwrap();
        assert_eq!(json, format!("\"{raw}\""));
        let back: EscalationTriggerYaml = serde_json::from_str(&json).unwrap();
        assert_eq!(back.as_raw_str(), raw);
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
    assert_eq!(p.policy_id, "code_writer_default_escalation");
    assert_eq!(
        (p.schema_version.as_str(), p.enabled_default),
        (SCHEMA_VERSION, false)
    );
    assert_eq!(p.applies_to.agent_id.as_deref(), Some("code_writer"));
    assert_eq!(
        (p.max_chain_attempts, p.max_chain_wall_clock_seconds),
        (6, 7200)
    );
    assert_eq!((p.triggers.len(), p.tiers.len()), (6, 5));
    assert_eq!(
        (p.tiers[0].kind.as_str(), p.tiers[0].max_attempts),
        ("same_backend_retry", Some(2))
    );
    assert_eq!(p.tiers[1].kind, "backend_profile");
    assert_eq!(
        p.tiers[1].backend_profile_id.as_deref(),
        Some("claude_builder_frontier")
    );
    assert_eq!(
        (p.tiers[4].kind.as_str(), p.tiers[4].max_attempts),
        ("pause", None)
    );
}

#[test]
fn p058_catalog_file_deserializes_escalation_policies_section() {
    let cat: AgentCatalogFile = serde_yaml::from_str("backend_profiles: {claude_sonnet: {provider: claude, model: claude-sonnet-4-6}}\nescalation_policies:\n  - {policy_id: code_writer_default_escalation, schema_version: escalation_policy_v1, enabled_default: false, applies_to: {agent_id: code_writer}, max_chain_attempts: 6, max_chain_wall_clock_seconds: 7200, triggers: [contract_output_failure], tiers: [{tier_id: primary_retry, kind: same_backend_retry, max_attempts: 2}, {tier_id: human_pause, kind: pause}]}\n").unwrap();
    let ps = cat.escalation_policies.as_ref().unwrap();
    assert_eq!((ps.len(), ps[0].tiers.len()), (1, 2));
    assert_eq!(ps[0].policy_id, "code_writer_default_escalation");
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
        schema_version: SCHEMA_VERSION.into(),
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
    let d: EscalationPolicySnapshot =
        serde_json::from_str(&serde_json::to_string(&snap).unwrap()).unwrap();
    assert_eq!(
        (d.policy_id.as_str(), d.tiers.len(), d.triggers.len()),
        ("test_policy", 2, 2)
    );
    assert_eq!(d.policy_hash, "sha256:abc123def456");
    assert_eq!(
        d.digest_version.as_deref(),
        Some("escalation_blocker_digest_v1")
    );
    assert_eq!(d.rollout_override_state, None);
}

#[test]
fn p058_sec_001_unsafe_for_escalation_rejects_non_compute_types() {
    use workflow::definition::WorkflowState;
    let state = |state_type: Option<&str>, approval: Option<&str>| WorkflowState {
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
        assert!(!state(st, None).is_unsafe_for_escalation(), "{st:?}");
    }
    for (st, app) in [
        (Some("manual_gate"), None),
        (None, Some("required")),
        (Some("release"), None),
        (Some("side_effect"), None),
        (Some("publish"), None),
        (Some("unknown_future_type"), None),
    ] {
        assert!(state(st, app).is_unsafe_for_escalation(), "{st:?}/{app:?}");
    }
}
