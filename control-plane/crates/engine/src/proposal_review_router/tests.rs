use super::*;
use domain::ids::RunId;
use domain::routing::RoutingMetadata;

fn make_binding(
    agent_id: &str,
    routing_id: &str,
    stacks: &[&str],
    surfaces: &[&str],
    risks: &[&str],
    enabled: bool,
    rollout_wave: &str,
) -> CompiledDynamicAgentBinding {
    CompiledDynamicAgentBinding {
        binding_id: format!("bind-{agent_id}"),
        agent_id: agent_id.into(),
        resolved_agent_snapshot_json: "{}".into(),
        output_contracts: vec!["proposal_review_v1".into()],
        permission_hash: "ph".into(),
        worktree_hash: "wh".into(),
        mcp_profile_hash: "mh".into(),
        skill_hash: "sh".into(),
        routing_metadata_hash: "rmh".into(),
        enabled_for_proposal_review: enabled,
        rollout_wave: rollout_wave.into(),
        catalog_snapshot_hash: "csh".into(),
        routing_metadata: RoutingMetadata {
            routing_id: routing_id.into(),
            family: "proposal_reviewer".into(),
            capabilities: vec![],
            stacks: stacks.iter().map(|s| s.to_string()).collect(),
            surfaces: surfaces.iter().map(|s| s.to_string()).collect(),
            risks: risks.iter().map(|r| r.to_string()).collect(),
            enabled_for_proposal_review: enabled,
            rollout_wave: rollout_wave.into(),
            mandatory_when: vec![],
            usually_pair_with: vec![],
            close_alternatives: vec![],
            strong_proposal_keywords: vec![],
            strong_repo_files: vec![],
            strong_repo_symbols: vec![],
            score_weights: Default::default(),
        },
    }
}

fn product_owner() -> CompiledDynamicAgentBinding {
    make_binding(
        "proposal_reviewer_product_owner",
        "po",
        &[],
        &[],
        &[],
        true,
        "existing",
    )
}

fn architect() -> CompiledDynamicAgentBinding {
    make_binding(
        "proposal_reviewer_architect",
        "arch",
        &[],
        &[],
        &[],
        true,
        "existing",
    )
}

fn security_reviewer() -> CompiledDynamicAgentBinding {
    make_binding(
        "proposal_reviewer_security",
        "security",
        &[],
        &[],
        &["security"],
        true,
        "phase_3_core",
    )
}

fn route_review(
    bindings: &[CompiledDynamicAgentBinding],
    fingerprint: &ProposalFingerprint,
    options: &ReviewRoutingOptions,
) -> RoutingOutcome {
    route_proposal_reviewers(
        RunId::new(),
        "proposal_reviewed",
        1,
        bindings,
        fingerprint,
        options,
        &default_input_hashes(),
    )
}

fn default_input_hashes() -> InputSnapshotHashes {
    InputSnapshotHashes {
        workflow_snapshot_hash: "wsh".into(),
        catalog_snapshot_hash: "csh".into(),
        routing_metadata_hash: "rmh".into(),
        candidate_binding_hash: "cbh".into(),
        evidence_hash: "eh".into(),
        override_hash: None,
    }
}

#[test]
fn ui_macos_proposal_selects_ui_and_macos() {
    let bindings = vec![
        make_binding(
            "proposal_reviewer_ui",
            "ui",
            &[],
            &["macos", "swiftui"],
            &[],
            true,
            "existing",
        ),
        make_binding(
            "proposal_reviewer_macos",
            "macos",
            &["swift"],
            &["macos"],
            &[],
            true,
            "phase_3_core",
        ),
        make_binding(
            "proposal_reviewer_rust_architect",
            "rust_arch",
            &["rust"],
            &[],
            &[],
            true,
            "phase_3_core",
        ),
        product_owner(),
        architect(),
    ];

    let fingerprint = ProposalFingerprint {
        proposal_md5: "abc".into(),
        stacks: vec!["swift".into()],
        surfaces: vec!["macos".into(), "swiftui".into()],
        risks: vec![],
        strong_keywords: vec![],
        repo_signals: vec![],
        cross_stack_dependencies: vec![],
        baseline_gaps: vec![],
        evidence_refs: vec![],
    };

    let options = ReviewRoutingOptions {
        mode: ReviewRoutingMode::Dynamic,
        ..Default::default()
    };

    let outcome = route_review(&bindings, &fingerprint, &options);

    match outcome {
        RoutingOutcome::Success { plan, .. } => {
            let ids: Vec<&str> = plan
                .selected_agents
                .iter()
                .map(|a| a.agent_id.as_str())
                .collect();
            assert!(
                ids.contains(&"proposal_reviewer_ui"),
                "expected UI reviewer, got {:?}",
                ids
            );
            assert!(
                ids.contains(&"proposal_reviewer_macos"),
                "expected macOS reviewer, got {:?}",
                ids
            );
            assert!(
                !ids.contains(&"proposal_reviewer_rust_architect"),
                "rust_architect should not be selected for UI proposal"
            );
            assert!(plan.selected_agents.len() >= 2);
            assert!(plan.selected_agents.len() <= 5);
        }
        RoutingOutcome::Failure { failure_kind, .. } => {
            panic!("Expected success, got failure: {failure_kind}");
        }
    }
}

#[test]
fn rust_proposal_selects_rust_architect() {
    let bindings = vec![
        make_binding(
            "proposal_reviewer_rust_architect",
            "rust_arch",
            &["rust"],
            &["control-plane"],
            &["retry", "resume"],
            true,
            "phase_3_core",
        ),
        make_binding(
            "proposal_reviewer_reliability",
            "reliability",
            &[],
            &[],
            &["retry", "resume", "recovery"],
            true,
            "phase_3_core",
        ),
        make_binding(
            "proposal_reviewer_ui",
            "ui",
            &[],
            &["macos", "swiftui"],
            &[],
            true,
            "existing",
        ),
        product_owner(),
        architect(),
    ];

    let fingerprint = ProposalFingerprint {
        proposal_md5: "def".into(),
        stacks: vec!["rust".into()],
        surfaces: vec!["control-plane".into()],
        risks: vec!["retry".into(), "resume".into()],
        ..Default::default()
    };

    let options = ReviewRoutingOptions {
        mode: ReviewRoutingMode::Dynamic,
        ..Default::default()
    };

    let outcome = route_review(&bindings, &fingerprint, &options);

    match outcome {
        RoutingOutcome::Success { plan, .. } => {
            let ids: Vec<&str> = plan
                .selected_agents
                .iter()
                .map(|a| a.agent_id.as_str())
                .collect();
            assert!(ids.contains(&"proposal_reviewer_rust_architect"));
            assert!(ids.contains(&"proposal_reviewer_reliability"));
            assert!(!ids.contains(&"proposal_reviewer_ui"));
        }
        RoutingOutcome::Failure { failure_kind, .. } => {
            panic!("Expected success, got failure: {failure_kind}");
        }
    }
}

#[test]
fn selected_agent_contains_evidence_refs_for_each_score_term() {
    let mut binding = make_binding(
        "proposal_reviewer_reliability",
        "reliability",
        &["rust-backend"],
        &["background-work"],
        &["availability-sensitive"],
        true,
        "phase_3_core",
    );
    binding.routing_metadata.capabilities = vec!["retry".into(), "recovery".into()];

    let fingerprint = ProposalFingerprint {
        proposal_md5: "evidence".into(),
        stacks: vec!["rust-backend".into()],
        surfaces: vec!["background-work".into()],
        risks: vec!["availability-sensitive".into()],
        strong_keywords: vec!["retry".into()],
        repo_signals: vec!["rust-backend".into()],
        cross_stack_dependencies: vec!["rust-backend".into()],
        baseline_gaps: vec!["recovery".into()],
        evidence_refs: vec![],
    };

    let outcome = route_proposal_reviewers(
        RunId::new(),
        "proposal_reviewed",
        1,
        &[binding, product_owner(), architect()],
        &fingerprint,
        &ReviewRoutingOptions::default(),
        &default_input_hashes(),
    );

    let RoutingOutcome::Success { plan, .. } = outcome else {
        panic!("expected successful routing");
    };
    let reliability = plan
        .selected_agents
        .iter()
        .find(|agent| agent.agent_id == "proposal_reviewer_reliability")
        .expect("reliability reviewer should be selected");
    let evidence_types: std::collections::HashSet<&str> = reliability
        .evidence_refs
        .iter()
        .map(|evidence| evidence.evidence_type.as_str())
        .collect();

    for expected in [
        "stack_match",
        "surface_match",
        "risk_match",
        "strong_keyword_match",
        "repo_signal_match",
        "cross_stack_dependency_match",
        "baseline_gap_match",
    ] {
        assert!(
            evidence_types.contains(expected),
            "missing evidence ref for {expected}: {:?}",
            reliability.evidence_refs
        );
    }
}

#[test]
fn disabled_reviewer_is_ineligible() {
    let bindings = vec![
        make_binding(
            "proposal_reviewer_ios",
            "ios",
            &["swift"],
            &["ios"],
            &[],
            false,
            "later_wave",
        ),
        product_owner(),
        architect(),
    ];

    let fingerprint = ProposalFingerprint {
        proposal_md5: "ghi".into(),
        stacks: vec!["swift".into()],
        surfaces: vec!["ios".into()],
        ..Default::default()
    };

    let options = ReviewRoutingOptions {
        mode: ReviewRoutingMode::Dynamic,
        ..Default::default()
    };

    let outcome = route_review(&bindings, &fingerprint, &options);

    match outcome {
        RoutingOutcome::Success { plan, .. } => {
            assert_eq!(plan.ineligible_candidates.len(), 1);
            assert_eq!(
                plan.ineligible_candidates[0].agent_id,
                "proposal_reviewer_ios"
            );
            assert_eq!(
                plan.ineligible_candidates[0].reason,
                "disabled_by_rollout_wave"
            );
            // Falls back to product_owner + architect.
            let ids: Vec<&str> = plan
                .selected_agents
                .iter()
                .map(|a| a.agent_id.as_str())
                .collect();
            assert!(ids.contains(&"proposal_reviewer_product_owner"));
            assert!(ids.contains(&"proposal_reviewer_architect"));
        }
        RoutingOutcome::Failure { .. } => panic!("Expected success with fallback"),
    }
}

#[test]
fn force_exclude_on_mandatory_is_retained() {
    let mut binding = security_reviewer();
    binding.routing_metadata.mandatory_when = vec!["security".into()];

    let bindings = vec![binding, product_owner(), architect()];

    let fingerprint = ProposalFingerprint {
        proposal_md5: "jkl".into(),
        risks: vec!["security".into()],
        ..Default::default()
    };

    let options = ReviewRoutingOptions {
        mode: ReviewRoutingMode::Dynamic,
        force_exclude: vec!["proposal_reviewer_security".into()],
        ..Default::default()
    };

    let outcome = route_review(&bindings, &fingerprint, &options);

    // Per P060 §5: force_exclude may not remove mandatory reviewers.
    // The mandatory reviewer should still be selected.
    match outcome {
        RoutingOutcome::Success { plan, .. } => {
            let ids: Vec<&str> = plan
                .selected_agents
                .iter()
                .map(|a| a.agent_id.as_str())
                .collect();
            assert!(
                ids.contains(&"proposal_reviewer_security"),
                "mandatory reviewer must survive force_exclude"
            );
        }
        RoutingOutcome::Failure { .. } => panic!("Expected success"),
    }
}

#[test]
fn overlap_penalty_is_applied_to_lower_ranked_overlapping_candidates() {
    let bindings = vec![
        make_binding(
            "proposal_reviewer_rust_architect",
            "rust_arch",
            &["rust-backend"],
            &["persistence"],
            &["availability-sensitive", "backward-compatibility"],
            true,
            "phase_3_core",
        ),
        make_binding(
            "proposal_reviewer_reliability",
            "reliability",
            &["rust-backend"],
            &["persistence"],
            &["availability-sensitive", "idempotency"],
            true,
            "phase_3_core",
        ),
        product_owner(),
    ];
    let fingerprint = ProposalFingerprint {
        proposal_md5: "overlap".into(),
        stacks: vec!["rust-backend".into()],
        surfaces: vec!["persistence".into()],
        risks: vec![
            "availability-sensitive".into(),
            "backward-compatibility".into(),
            "idempotency".into(),
        ],
        ..Default::default()
    };

    let outcome = route_review(&bindings, &fingerprint, &ReviewRoutingOptions::default());

    let RoutingOutcome::Success { plan, .. } = outcome else {
        panic!("expected successful routing");
    };
    let overlapping = plan
        .selected_agents
        .iter()
        .find(|agent| agent.score_terms.overlap_penalty > 0)
        .expect("one selected lower-ranked reviewer should carry overlap penalty");
    assert!(
        overlapping.score_terms.overlap_penalty > 0,
        "lower-ranked overlapping candidate must carry an explicit overlap penalty"
    );
    let mut unpenalized_terms = overlapping.score_terms.clone();
    unpenalized_terms.overlap_penalty = 0;
    assert!(
        overlapping.score < unpenalized_terms.total(),
        "selected score must reflect the overlap penalty"
    );
}

#[test]
fn override_reason_is_recorded_in_routing_receipt_operator_actions() {
    let bindings = vec![
        make_binding(
            "proposal_reviewer_security",
            "security",
            &[],
            &[],
            &["security-sensitive"],
            true,
            "phase_3_core",
        ),
        product_owner(),
        architect(),
    ];
    let options = ReviewRoutingOptions {
        force_include: vec!["proposal_reviewer_security".into()],
        override_reason: Some("Security-sensitive API".into()),
        operator_id: Some("operator-1".into()),
        ..Default::default()
    };

    let outcome = route_proposal_reviewers(
        RunId::new(),
        "proposal_reviewed",
        1,
        &bindings,
        &ProposalFingerprint::default(),
        &options,
        &default_input_hashes(),
    );

    let RoutingOutcome::Success { receipt, .. } = outcome else {
        panic!("expected successful routing");
    };
    let actions: serde_json::Value = serde_json::from_str(
        receipt
            .operator_actions_json
            .as_deref()
            .expect("operator override reason must be persisted"),
    )
    .expect("operator actions JSON should parse");
    assert_eq!(actions["override_reason"], "Security-sensitive API");
    assert_eq!(actions["operator_id"], "operator-1");
    assert_eq!(actions["force_include"][0], "proposal_reviewer_security");
}

#[test]
fn override_conflict_force_include_exclude_same_agent() {
    let bindings = vec![security_reviewer()];

    let fingerprint = ProposalFingerprint {
        proposal_md5: "mno".into(),
        ..Default::default()
    };

    let options = ReviewRoutingOptions {
        mode: ReviewRoutingMode::Dynamic,
        force_include: vec!["proposal_reviewer_security".into()],
        force_exclude: vec!["proposal_reviewer_security".into()],
        ..Default::default()
    };

    let outcome = route_review(&bindings, &fingerprint, &options);

    match outcome {
        RoutingOutcome::Failure { failure_kind, .. } => {
            assert_eq!(failure_kind, RoutingFailureKind::OverrideConflict);
        }
        RoutingOutcome::Success { .. } => panic!("Expected override conflict failure"),
    }
}

#[test]
fn under_specified_falls_back_to_product_owner_architect() {
    let bindings = vec![product_owner(), architect()];

    let fingerprint = ProposalFingerprint {
        proposal_md5: "pqr".into(),
        // No matching stacks/surfaces/risks.
        ..Default::default()
    };

    let options = ReviewRoutingOptions {
        mode: ReviewRoutingMode::Dynamic,
        ..Default::default()
    };

    let outcome = route_review(&bindings, &fingerprint, &options);

    match outcome {
        RoutingOutcome::Success { plan, .. } => {
            let ids: Vec<&str> = plan
                .selected_agents
                .iter()
                .map(|a| a.agent_id.as_str())
                .collect();
            assert!(ids.contains(&"proposal_reviewer_product_owner"));
            assert!(ids.contains(&"proposal_reviewer_architect"));
            assert!(plan
                .warnings
                .contains(&"under_specified_selection".to_string()));
        }
        RoutingOutcome::Failure { .. } => panic!("Expected under_specified success"),
    }
}

#[test]
fn mandatory_overflow_prunes_to_reviewer_cap() {
    // Create 6 mandatory bindings (> MAX_SELECTED_REVIEWERS).
    let mut bindings = Vec::new();
    for i in 0..6 {
        let mut b = make_binding(
            &format!("reviewer_{i}"),
            &format!("r{i}"),
            &["rust"],
            &[],
            &[],
            true,
            "phase_3_core",
        );
        b.routing_metadata.mandatory_when = vec!["rust".into()];
        bindings.push(b);
    }

    let fingerprint = ProposalFingerprint {
        proposal_md5: "overflow".into(),
        stacks: vec!["rust".into()],
        ..Default::default()
    };

    let options = ReviewRoutingOptions {
        mode: ReviewRoutingMode::Dynamic,
        ..Default::default()
    };

    let outcome = route_review(&bindings, &fingerprint, &options);

    match outcome {
        RoutingOutcome::Success { plan, .. } => {
            assert_eq!(plan.selected_agents.len(), MAX_SELECTED_REVIEWERS);
            assert!(plan
                .warnings
                .contains(&"mandatory_overflow_pruned".to_string()));
            assert_eq!(
                plan.rejected_alternatives
                    .iter()
                    .filter(|alt| alt.reason == "mandatory_overflow_pruned")
                    .count(),
                1
            );
        }
        RoutingOutcome::Failure { .. } => panic!("Expected mandatory overflow pruning"),
    }
}

#[test]
fn selected_outputs_resolves_only_selected_reviewers() {
    let plan = AgentSelectionPlanV1 {
        schema_version: "1".into(),
        routing_rules_version: "1".into(),
        proposal_md5: "abc".into(),
        plan_hash: "test_hash".into(),
        mode: ReviewRoutingMode::Dynamic,
        fingerprint: vec![],
        selected_agents: vec![
            SelectedAgent {
                agent_id: "proposal_reviewer_security".into(),
                routing_id: "security".into(),
                score: 10,
                mandatory: false,
                override_source: None,
                score_terms: ScoreTerms::default(),
                rationale: "test".into(),
                evidence_refs: vec![],
                materialization_binding_id: "b1".into(),
            },
            SelectedAgent {
                agent_id: "proposal_reviewer_rust_architect".into(),
                routing_id: "rust_arch".into(),
                score: 8,
                mandatory: false,
                override_source: None,
                score_terms: ScoreTerms::default(),
                rationale: "test".into(),
                evidence_refs: vec![],
                materialization_binding_id: "b2".into(),
            },
        ],
        rejected_alternatives: vec![],
        ineligible_candidates: vec![],
        warnings: vec![],
        input_snapshot_hashes: InputSnapshotHashes::default(),
    };

    let available = vec![
        AvailableArtifact {
            artifact_id: "a1".into(),
            agent_id: "proposal_reviewer_security".into(),
            contract_id: "proposal_review_v1".into(),
            file_path: "/path/to/security_review.json".into(),
        },
        AvailableArtifact {
            artifact_id: "a2".into(),
            agent_id: "proposal_reviewer_rust_architect".into(),
            contract_id: "proposal_review_v1".into(),
            file_path: "/path/to/rust_review.json".into(),
        },
        // Stale artifact from unselected reviewer
        AvailableArtifact {
            artifact_id: "a3".into(),
            agent_id: "proposal_reviewer_ui".into(),
            contract_id: "proposal_review_v1".into(),
            file_path: "/path/to/ui_review.json".into(),
        },
        // Different contract
        AvailableArtifact {
            artifact_id: "a4".into(),
            agent_id: "proposal_reviewer_security".into(),
            contract_id: "other_contract".into(),
            file_path: "/path/to/other.json".into(),
        },
    ];

    let result = resolve_selected_outputs(&plan, &available, "proposal_review_v1");
    assert_eq!(result.reviewer_count, 2);
    assert_eq!(result.selected_review_artifacts.len(), 2);
    assert_eq!(result.ignored_artifacts.len(), 1);
    assert_eq!(result.ignored_artifacts[0].agent_id, "proposal_reviewer_ui");
    assert!(!result.legacy_fixed_mode);
    assert_eq!(result.selection_plan_hash, "test_hash");
}

#[test]
fn dynamic_mode_is_default() {
    let opts = ReviewRoutingOptions::default();
    assert_eq!(opts.mode, ReviewRoutingMode::Dynamic);
}

#[test]
fn deterministic_plan_hash() {
    let bindings = vec![
        security_reviewer(),
        make_binding(
            "proposal_reviewer_api_contract",
            "api",
            &[],
            &[],
            &["api"],
            true,
            "phase_3_core",
        ),
        product_owner(),
        architect(),
    ];

    let fingerprint = ProposalFingerprint {
        proposal_md5: "det".into(),
        risks: vec!["security".into(), "api".into()],
        ..Default::default()
    };

    let options = ReviewRoutingOptions {
        mode: ReviewRoutingMode::Dynamic,
        ..Default::default()
    };

    let hashes: InputSnapshotHashes = default_input_hashes();

    // Run twice with the same inputs.
    let outcome1 = route_proposal_reviewers(
        RunId::new(),
        "s",
        1,
        &bindings,
        &fingerprint,
        &options,
        &hashes,
    );
    let outcome2 = route_proposal_reviewers(
        RunId::new(),
        "s",
        1,
        &bindings,
        &fingerprint,
        &options,
        &hashes,
    );

    let (plan1, plan2) = match (outcome1, outcome2) {
        (RoutingOutcome::Success { plan: p1, .. }, RoutingOutcome::Success { plan: p2, .. }) => {
            (p1, p2)
        }
        _ => panic!("Both should succeed"),
    };

    assert_eq!(
        plan1.plan_hash, plan2.plan_hash,
        "plan_hash must be deterministic"
    );
    assert_eq!(
        plan1
            .selected_agents
            .iter()
            .map(|a| &a.agent_id)
            .collect::<Vec<_>>(),
        plan2
            .selected_agents
            .iter()
            .map(|a| &a.agent_id)
            .collect::<Vec<_>>(),
        "selected order must be deterministic"
    );
}

/// P060 §17: selected_outputs_from aggregation works for 2, 3, 4, and 5 reviewers.
#[test]
fn selected_outputs_from_handles_2_to_5_reviewer_counts() {
    let reviewer_ids = [
        "proposal_reviewer_security",
        "proposal_reviewer_rust_architect",
        "proposal_reviewer_reliability",
        "proposal_reviewer_api_contract",
        "proposal_reviewer_observability_rollout",
    ];

    for count in 2..=5 {
        let selected_agents: Vec<SelectedAgent> = reviewer_ids[..count]
            .iter()
            .enumerate()
            .map(|(i, id)| SelectedAgent {
                agent_id: id.to_string(),
                routing_id: format!("r{}", i),
                score: 10 - i as i64,
                mandatory: false,
                override_source: None,
                score_terms: ScoreTerms::default(),
                rationale: "test".into(),
                evidence_refs: vec![],
                materialization_binding_id: format!("b{}", i),
            })
            .collect();

        let plan = AgentSelectionPlanV1 {
            schema_version: "1".into(),
            routing_rules_version: "1".into(),
            proposal_md5: "test".into(),
            plan_hash: format!("hash_{}", count),
            mode: ReviewRoutingMode::Dynamic,
            fingerprint: vec![],
            selected_agents,
            rejected_alternatives: vec![],
            ineligible_candidates: vec![],
            warnings: vec![],
            input_snapshot_hashes: InputSnapshotHashes::default(),
        };

        // Create artifacts: one for each selected + one stale unselected.
        let mut available: Vec<AvailableArtifact> = reviewer_ids[..count]
            .iter()
            .enumerate()
            .map(|(i, id)| AvailableArtifact {
                artifact_id: format!("art_{}", i),
                agent_id: id.to_string(),
                contract_id: "proposal_review_v1".into(),
                file_path: format!("/path/{}.json", id),
            })
            .collect();
        // Stale artifact from an unselected reviewer.
        available.push(AvailableArtifact {
            artifact_id: "stale".into(),
            agent_id: "proposal_reviewer_ux".into(),
            contract_id: "proposal_review_v1".into(),
            file_path: "/path/stale_ux.json".into(),
        });

        let result = resolve_selected_outputs(&plan, &available, "proposal_review_v1");
        assert_eq!(
            result.reviewer_count, count,
            "reviewer_count for {count} selected"
        );
        assert_eq!(
            result.selected_review_artifacts.len(),
            count,
            "selected artifacts for {count} selected"
        );
        assert_eq!(
            result.ignored_artifacts.len(),
            1,
            "stale artifact ignored for {count} selected"
        );
        assert_eq!(result.selection_plan_hash, format!("hash_{}", count));
        assert!(!result.legacy_fixed_mode);
    }
}
