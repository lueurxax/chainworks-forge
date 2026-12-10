use domain::{ids::RunId, review_context::*};

fn source(run_id: RunId) -> SourceReference {
    SourceReference {
        run_id,
        name: "review".into(),
        producing_generation: 1,
        source_sha256: "a".repeat(64),
    }
}

#[test]
fn review_context_source_requires_exact_producing_identity() {
    let mut reference = source(RunId::new());
    reference.validate().unwrap();
    reference.producing_generation = 0;
    assert!(reference.validate().is_err());
    reference.producing_generation = 1;
    reference.source_sha256 = "A".repeat(64);
    assert!(reference.validate().is_err());
    let json = serde_json::to_value(source(reference.run_id)).unwrap();
    assert!(json.get("producing_generation").is_some());
    assert!(json.get("snapshot_generation").is_none());
}

#[test]
fn review_context_all_owners_must_verify_and_absence_remains_unknown() {
    let run = RunId::new();
    let item = ReviewItemRevision {
        run_id: run,
        source_review_pass_id: "R1".into(),
        item_id: "merged".into(),
        item_revision: 1,
        previous_item_revision: None,
        obligation: None,
        criteria: vec![ReviewCriterion {
            criterion_id: "c".into(),
            required: true,
            sources: vec![],
            source_issue_ids: vec![],
        }],
    };
    let owners = vec![
        DecisionIssuer::Reviewer {
            agent_execution_id: "a".into(),
        },
        DecisionIssuer::Reviewer {
            agent_execution_id: "b".into(),
        },
    ];
    let assignments = vec![CriterionAssignment {
        item_id: item.item_id.clone(),
        item_revision: 1,
        criterion_id: "c".into(),
        owners: owners.clone(),
    }];
    let decision = |issuer, status| ReviewItemDecisionV1 {
        schema_version: 1,
        run_id: run,
        source_review_pass_id: "R1".into(),
        item_id: "merged".into(),
        item_revision: 1,
        reviewed_proposal: source(run),
        issuer,
        review_pass_id: "R2".into(),
        decision_id: "d".into(),
        expected_previous_decision_id: None,
        criterion_results: vec![CriterionResult {
            criterion_id: "c".into(),
            status,
            basis: "checked".into(),
            evidence: vec![],
        }],
    };
    assert_eq!(
        item_status(&item, &assignments, &[]),
        ReviewItemStatus::Unverified
    );
    let a = decision(owners[0].clone(), CriterionStatus::Verified);
    assert_eq!(
        item_status(&item, &assignments, &[a.clone()]),
        ReviewItemStatus::Unverified
    );
    assert_eq!(
        item_status(
            &item,
            &assignments,
            &[
                a.clone(),
                decision(owners[1].clone(), CriterionStatus::Open)
            ]
        ),
        ReviewItemStatus::Open
    );
    assert_eq!(
        item_status(
            &item,
            &assignments,
            &[
                a.clone(),
                decision(owners[1].clone(), CriterionStatus::Verified)
            ]
        ),
        ReviewItemStatus::Verified
    );
    assert_eq!(item_status(&item, &[], &[a]), ReviewItemStatus::Unverified);
}
