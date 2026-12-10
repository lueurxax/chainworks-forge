use anyhow::Result;
use db::repos::review_context as reviews;
use domain::{
    ids::{AgentExecutionId, IdeaId, RunId, StageExecutionId},
    review_context::*,
};
use serde_json::json;
use sqlx::SqlitePool;

fn normative_case(id: &str) -> serde_json::Value {
    let fixture: serde_json::Value = serde_json::from_str(include_str!(
        "../../../../docs/evidence/rollout-contract/review-context/failure-cases.fixture.json"
    ))
    .unwrap();
    fixture["cases"]
        .as_array()
        .unwrap()
        .iter()
        .find(|case| case["case_id"] == id)
        .unwrap()
        .clone()
}

fn assert_normative_counters(id: &str, actual: &ReviewPassReadback) {
    let expected = normative_case(id)["expected"].clone();
    for (field, value) in [
        ("answered_item_count", actual.answered_item_count),
        ("verified_item_count", actual.verified_item_count),
        ("reopened_item_count", actual.reopened_item_count),
    ] {
        if let Some(expected) = expected.get(field) {
            assert_eq!(json!(value), *expected, "{id}: {field}");
        }
    }
}

struct Fixture {
    pool: SqlitePool,
    run: RunId,
    stage: String,
    owners: Vec<DecisionIssuer>,
}

impl Fixture {
    async fn seed(url: &str) -> Result<Self> {
        let pool = db::pool::create_pool(url).await?;
        let run = RunId::new();
        let idea = IdeaId::new().to_string();
        let stage = StageExecutionId::new().to_string();
        sqlx::query("INSERT INTO ideas(id,title,body,created_at) VALUES (?,'test','test','now')")
            .bind(&idea)
            .execute(&pool)
            .await?;
        sqlx::query("INSERT INTO runs(id,idea_id,status,workflow_id,workflow_title,workspace_root,artifact_root,started_at,current_state) VALUES (?,?,'running','wf','wf','unused','unused','now','review')")
            .bind(run.to_string()).bind(idea).execute(&pool).await?;
        sqlx::query("INSERT INTO stage_executions(id,run_id,stage_id,label,status,started_at) VALUES (?,?,'review','review','running','now')")
            .bind(&stage).bind(run.to_string()).execute(&pool).await?;
        let mut owners = Vec::new();
        for i in 0..3 {
            let id = AgentExecutionId::new().to_string();
            sqlx::query("INSERT INTO agent_executions(id,stage_execution_id,owner_id,agent_id,provider,status,started_at) VALUES (?,?,?,?,'fixture','completed','now')")
                .bind(&id).bind(&stage).bind(&stage).bind(format!("reviewer{i}")).execute(&pool).await?;
            owners.push(DecisionIssuer::Reviewer {
                agent_execution_id: id,
            });
        }
        Ok(Self {
            pool,
            run,
            stage,
            owners,
        })
    }

    /// Fixture-side accepted publications use the same immutable output schema
    /// and byte validation as the production repository reader.
    async fn publish(
        &self,
        name: &str,
        body: &str,
        issuer: Option<&DecisionIssuer>,
    ) -> Result<SourceReference> {
        let mut tx = self.pool.begin().await?;
        let generation: i64 = sqlx::query_scalar(
            "SELECT COALESCE(MAX(generation),0)+1 FROM workflow_output_generations WHERE run_id=?",
        )
        .bind(self.run.to_string())
        .fetch_one(&mut *tx)
        .await?;
        let agent = match issuer {
            Some(DecisionIssuer::Reviewer { agent_execution_id }) => {
                Some(agent_execution_id.as_str())
            }
            _ => None,
        };
        let hash = db::evidence_spool::sha256_hex(body.as_bytes());
        sqlx::query("INSERT INTO workflow_output_generations VALUES (?,?,?,?,?,'[]',?,?, 'now')")
            .bind(self.run.to_string())
            .bind(generation)
            .bind(&self.stage)
            .bind(agent)
            .bind(generation - 1)
            .bind(format!("fixture{generation}"))
            .bind(&hash)
            .execute(&mut *tx)
            .await?;
        sqlx::query("INSERT OR IGNORE INTO workflow_output_objects VALUES (?,?,?)")
            .bind(&hash)
            .bind(body.len() as i64)
            .bind(body.as_bytes())
            .execute(&mut *tx)
            .await?;
        sqlx::query(
            "INSERT INTO workflow_output_versions (run_id,generation,name,sha256) VALUES (?,?,?,?)",
        )
        .bind(self.run.to_string())
        .bind(generation)
        .bind(name)
        .bind(&hash)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(SourceReference {
            run_id: self.run,
            name: name.into(),
            producing_generation: generation,
            source_sha256: hash,
        })
    }

    async fn plan(&self, pass: &str, proposal: SourceReference) -> Result<ReviewerScopePlan> {
        let sources = self
            .publish(
                "review_sources",
                r#"{"issues":["one","two","three"]}"#,
                None,
            )
            .await?;
        let criteria = (0..3)
            .map(|i| ReviewCriterion {
                criterion_id: format!("c{i}"),
                required: true,
                sources: vec![EvidenceReference {
                    source: sources.clone(),
                    selector: EvidenceSelector::JsonPointer {
                        pointer: format!("/issues/{i}"),
                    },
                }],
                source_issue_ids: vec![SourceIssueReference {
                    source: sources.clone(),
                    issue_id: format!("original-{i}"),
                }],
            })
            .collect();
        let item = ReviewItemRevision {
            run_id: self.run,
            source_review_pass_id: "source-R1".into(),
            item_id: "merged".into(),
            item_revision: 1,
            previous_item_revision: None,
            obligation: None,
            criteria,
        };
        let assignments = (0..3)
            .map(|i| CriterionAssignment {
                item_id: "merged".into(),
                item_revision: 1,
                criterion_id: format!("c{i}"),
                owners: if i == 0 {
                    self.owners[..2].to_vec()
                } else {
                    vec![self.owners[i].clone()]
                },
            })
            .collect();
        Ok(ReviewerScopePlan {
            run_id: self.run,
            source_review_pass_id: "source-R1".into(),
            review_pass_id: pass.into(),
            reviewed_proposal: proposal,
            items: vec![item],
            assignments,
        })
    }

    async fn scope(&self, plan: &ReviewerScopePlan) -> Result<()> {
        let mut tx = self.pool.begin().await?;
        reviews::accept_scope_plan_tx(&mut tx, plan).await?;
        tx.commit().await?;
        Ok(())
    }

    fn decision(
        &self,
        plan: &ReviewerScopePlan,
        owner: usize,
        id: &str,
        previous: Option<&str>,
        statuses: &[(&str, CriterionStatus)],
    ) -> ReviewItemDecisionV1 {
        ReviewItemDecisionV1 {
            schema_version: 1,
            run_id: self.run,
            source_review_pass_id: plan.source_review_pass_id.clone(),
            item_id: "merged".into(),
            item_revision: 1,
            reviewed_proposal: plan.reviewed_proposal.clone(),
            issuer: self.owners[owner].clone(),
            review_pass_id: plan.review_pass_id.clone(),
            decision_id: id.into(),
            expected_previous_decision_id: previous.map(str::to_owned),
            criterion_results: statuses
                .iter()
                .map(|(criterion, status)| CriterionResult {
                    criterion_id: (*criterion).into(),
                    status: *status,
                    basis: "exact independent check".into(),
                    evidence: plan.items[0]
                        .criteria
                        .iter()
                        .find(|c| c.criterion_id == *criterion)
                        .unwrap()
                        .sources
                        .clone(),
                })
                .collect(),
        }
    }

    async fn deliver(
        &self,
        decision: &ReviewItemDecisionV1,
    ) -> Result<(DecisionReceipt, SourceReference)> {
        let source = self
            .publish(
                "reviewer_output",
                &json!({"review_item_decisions":[decision]}).to_string(),
                Some(&decision.issuer),
            )
            .await?;
        Ok((self.accept(decision, &source).await?, source))
    }

    async fn accept(
        &self,
        decision: &ReviewItemDecisionV1,
        source: &SourceReference,
    ) -> Result<DecisionReceipt> {
        let mut tx = self.pool.begin().await?;
        let receipt = reviews::accept_decision_tx(&mut tx, decision, source).await?;
        tx.commit().await?;
        Ok(receipt)
    }

    async fn read(&self) -> Result<ReviewPassReadback> {
        Ok(reviews::readback(&self.pool, self.run)
            .await?
            .passes
            .remove(0))
    }
}

#[tokio::test]
async fn review_context_merged_criteria_cas_replay_reopen_and_restart() -> Result<()> {
    use CriterionStatus::{Open, Verified};
    let dir = tempfile::tempdir()?;
    let url = format!(
        "sqlite://{}?mode=rwc",
        dir.path().join("review.db").display()
    );
    let mut f = Fixture::seed(&url).await?;
    // Coverage is durable even before reviewer assignments exist.
    let mut tx = f.pool.begin().await?;
    reviews::record_author_answers_tx(
        &mut tx,
        f.run,
        "source-R1",
        &["merged".into(), "merged".into()],
    )
    .await?;
    tx.commit().await?;
    let proposal = f.publish("proposal_current", "proposal v1", None).await?;
    let plan = f.plan("R2", proposal).await?;
    f.scope(&plan).await?;
    f.scope(&plan).await?;
    assert_normative_counters("deferred-response", &f.read().await?);
    let a = f.decision(&plan, 0, "a", None, &[("c0", Verified)]);
    f.deliver(&a).await?;
    let b = f.decision(&plan, 1, "b", None, &[("c0", Open), ("c1", Verified)]);
    f.deliver(&b).await?;
    assert_normative_counters("mixed-independent-source-decisions", &f.read().await?);
    assert_eq!(f.read().await?.items[0].status, ReviewItemStatus::Open);
    let c = f.decision(&plan, 2, "c", None, &[("c2", Verified)]);
    f.deliver(&c).await?;
    let fixed = f.decision(
        &plan,
        1,
        "fixed",
        Some("b"),
        &[("c0", Verified), ("c1", Verified)],
    );
    let (receipt, publication) = f.deliver(&fixed).await?;
    assert_eq!(receipt.status, ReviewItemStatus::Verified);
    f.pool.close().await;
    f.pool = db::pool::create_pool(&url).await?;
    assert_eq!(f.accept(&fixed, &publication).await?, receipt);
    let verified = f.read().await?;
    assert_normative_counters("revision-bound-verification-replay", &verified);
    assert_eq!(
        json!(verified
            .decisions
            .iter()
            .filter(|d| d.decision.decision_id == fixed.decision_id)
            .count()),
        normative_case("revision-bound-verification-replay")["expected"]
            ["independent_decision_count"]
    );
    let mut changed = fixed.clone();
    changed.criterion_results[0].status = Open;
    assert!(matches!(
        f.accept(&changed, &publication)
            .await
            .unwrap_err()
            .downcast_ref(),
        Some(ReviewContextError::ReplayConflict)
    ));
    let stale = f.decision(&plan, 1, "stale-cas", Some("b"), &[("c0", Open)]);
    assert!(matches!(
        f.deliver(&stale).await.unwrap_err().downcast_ref(),
        Some(ReviewContextError::PreviousDecisionConflict)
    ));
    let negative = f.decision(
        &plan,
        1,
        "negative",
        Some("fixed"),
        &[("c0", Open), ("c1", Verified)],
    );
    let (reopened, negative_publication) = f.deliver(&negative).await?;
    assert!(reopened.reopened);
    f.pool.close().await;
    f.pool = db::pool::create_pool(&url).await?;
    f.accept(&negative, &negative_publication).await?;
    let reopened_state = f.read().await?;
    assert_normative_counters("revision-bound-reopen-replay", &reopened_state);
    let normative_reopen = normative_case("revision-bound-reopen-replay");
    assert_eq!(
        json!(reopened_state
            .history
            .iter()
            .filter(|event| event.reopened)
            .count()),
        normative_reopen["expected"]["reopen_event_count"]
    );
    assert_eq!(
        json!(if reopened.reopened {
            "reopened"
        } else {
            "unchanged"
        }),
        normative_reopen["expected"]["accepted_state_transition"]
    );
    let still_open = f.decision(&plan, 1, "still-open", Some("negative"), &[("c0", Open)]);
    assert!(!f.deliver(&still_open).await?.0.reopened);
    let before = f.read().await?;
    assert_eq!(
        (
            before.answered_item_count,
            before.verified_item_count,
            before.reopened_item_count
        ),
        (1, 0, 1)
    );
    assert_eq!(before.history.len(), 6);
    f.pool.close().await;
    f.pool = db::pool::create_pool(&url).await?;
    assert_eq!(f.read().await?, before);
    let stored: String =
        sqlx::query_scalar("SELECT payload_json FROM review_item_revisions WHERE run_id=?")
            .bind(f.run.to_string())
            .fetch_one(&f.pool)
            .await?;
    let item: ReviewItemRevision = serde_json::from_str(&stored)?;
    assert_eq!(
        item.criteria
            .iter()
            .flat_map(|c| &c.source_issue_ids)
            .count(),
        3
    );
    Ok(())
}

#[tokio::test]
async fn review_context_old_proposal_decisions_do_not_change_current_counters() -> Result<()> {
    use CriterionStatus::{Open, Verified};
    let f = Fixture::seed("sqlite::memory:").await?;
    let proposal = f.publish("proposal_current", "proposal v1", None).await?;
    let first = f.plan("R2", proposal).await?;
    f.scope(&first).await?;
    let a = f.decision(&first, 0, "a", None, &[("c0", Verified)]);
    let (old_receipt, old_publication) = f.deliver(&a).await?;
    let b = f.decision(&first, 1, "b", None, &[("c0", Verified), ("c1", Verified)]);
    f.deliver(&b).await?;
    f.deliver(&f.decision(&first, 2, "c", None, &[("c2", Verified)]))
        .await?;
    assert_eq!(f.read().await?.verified_item_count, 1);
    let proposal = f.publish("proposal_current", "proposal v2", None).await?;
    // The verified gauge changes at author acceptance, before another scope.
    assert_eq!(f.read().await?.verified_item_count, 0);
    assert!(!f.read().await?.is_current_revision);
    let mut second = first.clone();
    second.review_pass_id = "R3".into();
    second.reviewed_proposal = proposal;
    f.scope(&second).await?;
    assert_eq!(
        f.read().await?.items[0].status,
        ReviewItemStatus::Unverified
    );
    assert_eq!(f.accept(&a, &old_publication).await?, old_receipt);
    let before_stale = f.read().await?;
    let late_positive = f.decision(&first, 0, "late-positive", Some("a"), &[("c0", Verified)]);
    assert!(!f.deliver(&late_positive).await?.0.is_current_revision);
    let after_stale = f.read().await?;
    let expected_stale = normative_case("superseded-verdict")["expected"].clone();
    assert_eq!(
        json!(after_stale.verified_item_count as i64 - before_stale.verified_item_count as i64),
        expected_stale["verified_count_delta"]
    );
    assert_eq!(
        json!(after_stale.reopened_item_count as i64 - before_stale.reopened_item_count as i64),
        expected_stale["reopened_count_delta"]
    );
    assert_eq!(
        json!(after_stale
            .decisions
            .iter()
            .any(|d| d.decision.decision_id == late_positive.decision_id
                && d.decision.reviewed_proposal == first.reviewed_proposal)),
        expected_stale["prior_revision_evidence_retained"]
    );
    let old_negative = f.decision(&first, 1, "old-negative", Some("b"), &[("c0", Open)]);
    assert!(!f.deliver(&old_negative).await?.0.is_current_revision);
    assert_eq!(f.read().await?.reopened_item_count, 0);
    assert_eq!(
        f.read().await?.items[0].status,
        ReviewItemStatus::Unverified
    );
    let now_negative = f.decision(&second, 1, "now-negative", None, &[("c0", Open)]);
    assert!(f.deliver(&now_negative).await?.0.reopened);
    assert_eq!(f.read().await?.reopened_item_count, 1);
    // Replaying the original assignment cannot move the current pointer back.
    f.scope(&first).await?;
    assert_eq!(f.read().await?.review_pass_id, "R3");
    Ok(())
}

#[tokio::test]
async fn review_context_missing_owners_wrong_sources_and_changed_item_revision_fail_closed(
) -> Result<()> {
    let f = Fixture::seed("sqlite::memory:").await?;
    let proposal = f.publish("proposal_current", "proposal", None).await?;
    let mut plan = f.plan("R2", proposal).await?;
    plan.assignments.clear();
    f.scope(&plan).await?;
    assert_eq!(
        f.read().await?.items[0].status,
        ReviewItemStatus::Unverified
    );
    let decision = f.decision(
        &plan,
        0,
        "unassigned",
        None,
        &[("c0", CriterionStatus::Verified)],
    );
    assert!(matches!(
        f.deliver(&decision).await.unwrap_err().downcast_ref(),
        Some(ReviewContextError::UnauthorizedIssuer)
    ));
    let mut changed = plan.clone();
    changed.review_pass_id = "R3".into();
    changed.items[0].criteria[0].required = false;
    assert!(matches!(
        f.scope(&changed).await.unwrap_err().downcast_ref(),
        Some(ReviewContextError::RevisionConflict)
    ));
    changed.items[0].item_revision = 2;
    changed.items[0].previous_item_revision = Some(1);
    f.scope(&changed).await?;
    let mut wrong = changed.clone();
    wrong.review_pass_id = "R4".into();
    wrong.reviewed_proposal.source_sha256 = "0".repeat(64);
    assert!(matches!(
        f.scope(&wrong).await.unwrap_err().downcast_ref(),
        Some(ReviewContextError::IntegrityMismatch)
    ));
    let later = f.publish("unrelated", "independent", None).await?;
    let mut projected = plan.reviewed_proposal.clone();
    projected.producing_generation = later.producing_generation;
    assert!(
        reviews::verify_source_tx(&mut *f.pool.acquire().await?, &projected)
            .await
            .is_err()
    );
    Ok(())
}

#[tokio::test]
async fn review_context_claim_policy_evidence_and_event_transaction_are_enforced() -> Result<()> {
    let f = Fixture::seed("sqlite::memory:").await?;
    let proposal = f.publish("proposal_current", "proposal", None).await?;
    let mut plan = f.plan("R2", proposal).await?;
    plan.items[0].criteria.truncate(1);
    plan.assignments.truncate(1);
    plan.assignments[0].owners = vec![f.owners[0].clone()];
    f.scope(&plan).await?;
    let decision = f.decision(
        &plan,
        0,
        "claim-verified",
        None,
        &[("c0", CriterionStatus::Verified)],
    );
    let publication = f
        .publish(
            "reviewer_output",
            &json!({"review_item_decisions":[decision]}).to_string(),
            Some(&decision.issuer),
        )
        .await?;
    let DecisionIssuer::Reviewer { agent_execution_id } = &f.owners[0] else {
        unreachable!()
    };
    sqlx::query("UPDATE agent_executions SET status='running' WHERE id=?")
        .bind(agent_execution_id)
        .execute(&f.pool)
        .await?;
    assert!(matches!(
        f.accept(&decision, &publication)
            .await
            .unwrap_err()
            .downcast_ref(),
        Some(ReviewContextError::UnauthorizedIssuer)
    ));
    let payload = json!({"p058_claimed":{"agent_execution_id":agent_execution_id}});
    sqlx::query("INSERT INTO work_items(id,kind,payload_json,status,run_id,stage_id,created_at,scheduled_at) VALUES (?,'invoke_agent',?,'running',?,'review','now','now')")
        .bind(agent_execution_id).bind(payload.to_string()).bind(f.run.to_string()).execute(&f.pool).await?;
    sqlx::query("INSERT INTO artifact_source_generation_claims(run_id,owner_id,stage_execution_id,agent_execution_id,source_work_item_id,created_at,updated_at) VALUES (?1,?2,?2,?3,?3,'now','now')")
        .bind(f.run.to_string()).bind(&f.stage).bind(agent_execution_id).execute(&f.pool).await?;
    sqlx::query("CREATE TRIGGER reject_review_event BEFORE INSERT ON review_item_events BEGIN SELECT RAISE(ABORT,'fixture event failure'); END")
        .execute(&f.pool).await?;
    assert!(f.accept(&decision, &publication).await.is_err());
    let rolled_back = f.read().await?;
    assert!(rolled_back.decisions.is_empty());
    assert!(rolled_back.history.is_empty());
    assert_eq!(rolled_back.verified_item_count, 0);
    sqlx::query("DROP TRIGGER reject_review_event")
        .execute(&f.pool)
        .await?;
    assert_eq!(
        f.accept(&decision, &publication).await?.status,
        ReviewItemStatus::Verified
    );
    let mut no_evidence = f.decision(
        &plan,
        0,
        "without-evidence",
        Some("claim-verified"),
        &[("c0", CriterionStatus::Open)],
    );
    no_evidence.criterion_results[0].evidence.clear();
    assert!(matches!(
        f.deliver(&no_evidence).await.unwrap_err().downcast_ref(),
        Some(ReviewContextError::Invalid("criterion result"))
    ));

    let policy_result = f
        .publish(
            "policy_result",
            r#"{"policy":"fixture","result":"verified"}"#,
            None,
        )
        .await?;
    let policy = DecisionIssuer::Policy {
        policy_id: "fixture".into(),
        policy_version: "1".into(),
        result_receipt: policy_result,
    };
    let mut policy_plan = plan.clone();
    policy_plan.review_pass_id = "policy-R2".into();
    policy_plan.assignments[0].owners = vec![policy.clone()];
    f.scope(&policy_plan).await?;
    let mut policy_decision = f.decision(
        &policy_plan,
        0,
        "policy-decision",
        None,
        &[("c0", CriterionStatus::Verified)],
    );
    policy_decision.issuer = policy;
    assert_eq!(
        f.deliver(&policy_decision).await?.0.status,
        ReviewItemStatus::Verified
    );
    assert_eq!(f.read().await?.verified_item_count, 1);
    Ok(())
}

async fn assert_invalid_fragment_rolls_back(
    body: &str,
    selector: EvidenceSelector,
    expected_error: &str,
) -> Result<()> {
    let f = Fixture::seed("sqlite::memory:").await?;
    let proposal = f.publish("proposal_current", "proposal", None).await?;
    let plan = f.plan("R2", proposal).await?;
    f.scope(&plan).await?;
    let source = f.publish("invalid_evidence", body, None).await?;
    let mut decision = f.decision(
        &plan,
        0,
        "invalid-fragment",
        None,
        &[("c0", CriterionStatus::Verified)],
    );
    decision.criterion_results[0].evidence = vec![EvidenceReference { source, selector }];
    let publication = f
        .publish(
            "reviewer_output",
            &json!({"review_item_decisions":[decision]}).to_string(),
            Some(&decision.issuer),
        )
        .await?;
    let before = f.read().await?;
    let mut tx = f.pool.begin().await?;
    reviews::record_author_answers_tx(&mut tx, f.run, "source-R1", &["merged".into()]).await?;
    let result = reviews::accept_decision_tx(&mut tx, &decision, &publication).await;
    tx.rollback().await?;
    let error = result.expect_err("an unusable fragment must reject decision acceptance");
    assert!(error.to_string().contains(expected_error), "{error}");
    assert_eq!(
        f.read().await?,
        before,
        "failed decision transaction changed accepted state"
    );
    Ok(())
}

#[tokio::test]
async fn review_context_missing_evidence_pointer_rolls_back_decision() -> Result<()> {
    assert_invalid_fragment_rolls_back(
        r#"{"present":"value"}"#,
        EvidenceSelector::JsonPointer {
            pointer: "/missing".into(),
        },
        "not_found",
    )
    .await
}

#[tokio::test]
async fn review_context_duplicate_evidence_keys_roll_back_decision() -> Result<()> {
    assert_invalid_fragment_rolls_back(
        r#"{"key":"first","key":"second"}"#,
        EvidenceSelector::JsonPointer {
            pointer: "/key".into(),
        },
        "invalid_selector",
    )
    .await
}

#[tokio::test]
async fn review_context_oversized_evidence_fragment_rolls_back_decision() -> Result<()> {
    let body = "x".repeat(65_537);
    assert_invalid_fragment_rolls_back(
        &body,
        EvidenceSelector::Bytes {
            start: 0,
            end: body.len() as u64,
        },
        "fragment_too_large",
    )
    .await
}

fn shadow_projection(f: &Fixture, plan: &ReviewerScopePlan) -> serde_json::Value {
    json!({
        "review_obligation_schema_version":1,"obligations":[{
            "run_id":f.run,"source_review_pass_id":plan.source_review_pass_id,"item_id":"merged",
            "item_revision":1,"required":true,"owner_class":"proposal_writer","status":"open","status_basis":"selected finding","criteria":plan.items[0].criteria,
        }],
        "sources":[plan.reviewed_proposal,plan.items[0].criteria[0].sources[0].source],
        "avg_score":8.5,"min_score":8.0,"blocker_count":0,"transition":"decompose_proposal",
    })
}

async fn record_shadow(
    f: &Fixture,
    pass: &str,
    expected: &serde_json::Value,
    actual: &serde_json::Value,
    access: bool,
) -> Result<db::repos::review_context_admission::ShadowResult> {
    let mut tx = f.pool.begin().await?;
    let result = db::repos::review_context_admission::record_shadow_result_tx(
        &mut tx, f.run, pass, expected, actual, access,
    )
    .await?;
    tx.commit().await?;
    Ok(result)
}

async fn release_proof(
    f: &Fixture,
    shadow: &db::repos::review_context_admission::ShadowResult,
    issuer: Option<&DecisionIssuer>,
) -> Result<SourceReference> {
    use db::repos::review_context_admission::{
        AdmissionReleaseProof, CONTRACT_VERSION, CUTOVER_POLICY_REVISION,
    };
    let proof = AdmissionReleaseProof {
        schema_version: "p113_review_context_admission_v1".into(),
        build_identity: db::repos::review_context_admission::executing_build_identity()?.into(),
        contract_version: CONTRACT_VERSION,
        cutover_policy_revision: CUTOVER_POLICY_REVISION.into(),
        gate: "review-context".into(),
        gate_passed: true,
        shadow_id: shadow.shadow_id.clone(),
        shadow_sha256: shadow.shadow_sha256.clone(),
        admission_revision: shadow.admission_revision,
        status: "pass".into(),
        decision: "release".into(),
    };
    f.publish(
        "review_context_admission_proof",
        &serde_json::to_string(&proof)?,
        issuer,
    )
    .await
}

#[tokio::test]
async fn review_context_admission_requires_fresh_system_release_proof() -> Result<()> {
    use db::repos::review_context_admission as admission;
    let f = Fixture::seed("sqlite::memory:").await?;
    assert_eq!(admission::readback(&f.pool).await?.revision, 0);
    assert!(matches!(
        admission::check_admission(&f.pool, Some(1))
            .await
            .unwrap_err()
            .downcast_ref(),
        Some(admission::AdmissionError::Closed)
    ));
    admission::check_admission(&f.pool, None).await?;
    assert!(matches!(
        admission::check_admission(&f.pool, Some(2))
            .await
            .unwrap_err()
            .downcast_ref(),
        Some(admission::AdmissionError::UnsupportedVersion)
    ));
    let proposal = f.publish("proposal_current", "proposal", None).await?;
    let plan = f.plan("R2", proposal).await?;
    f.scope(&plan).await?;
    let projection = shadow_projection(&f, &plan);
    let shadow = record_shadow(&f, "shadow-R2", &projection, &projection, true).await?;
    assert_eq!((&*shadow.status, &*shadow.decision), ("pass", "release"));
    assert!(!admission::readback(&f.pool).await?.enabled);
    let forged = release_proof(&f, &shadow, Some(&f.owners[0])).await?;
    assert!(matches!(
        admission::enable_admission(&f.pool, shadow.admission_revision, &forged)
            .await
            .unwrap_err()
            .downcast_ref(),
        Some(admission::AdmissionError::InvalidProof)
    ));
    let proof = release_proof(&f, &shadow, None).await?;
    let enabled = admission::enable_admission(&f.pool, shadow.admission_revision, &proof).await?;
    assert!(enabled.enabled);
    assert_eq!(
        admission::enable_admission(&f.pool, shadow.admission_revision, &proof).await?,
        enabled
    );
    admission::check_admission(&f.pool, Some(1)).await?;
    assert_eq!(
        record_shadow(&f, "shadow-R2", &projection, &projection, true).await?,
        shadow
    );
    assert_eq!(admission::readback(&f.pool).await?, enabled);
    let mut changed = projection.clone();
    changed["blocker_count"] = json!(1);
    assert!(matches!(
        record_shadow(&f, "shadow-R2", &projection, &changed, true)
            .await
            .unwrap_err()
            .downcast_ref(),
        Some(admission::AdmissionError::ReplayConflict)
    ));
    assert_eq!(admission::readback(&f.pool).await?, enabled);
    let mut stale = f.pool.begin().await?;
    assert!(matches!(
        admission::enable_admission_tx(&mut stale, 0, &proof)
            .await
            .unwrap_err()
            .downcast_ref(),
        Some(admission::AdmissionError::RevisionConflict)
    ));
    stale.rollback().await?;
    let disabled = admission::disable_admission(&f.pool, "operator_close").await?;
    assert!(!disabled.enabled);
    assert_eq!(
        admission::disable_admission(&f.pool, "operator_close").await?,
        disabled
    );
    assert!(matches!(
        admission::check_admission(&f.pool, Some(1))
            .await
            .unwrap_err()
            .downcast_ref(),
        Some(admission::AdmissionError::Closed)
    ));
    Ok(())
}

#[tokio::test]
async fn review_context_admission_mismatch_closes_enrollment_preserving_frozen_data() -> Result<()>
{
    use db::repos::review_context_admission as admission;
    let dir = tempfile::tempdir()?;
    let url = format!(
        "sqlite://{}?mode=rwc",
        dir.path().join("admission.db").display()
    );
    let mut f = Fixture::seed(&url).await?;
    let frozen=json!({"execution":{"review_context_contract_version":1,"artifact_transport":"versioned_api"}}).to_string();
    sqlx::query("UPDATE runs SET workflow_snapshot_json=? WHERE id=?")
        .bind(&frozen)
        .bind(f.run.to_string())
        .execute(&f.pool)
        .await?;
    let proposal = f.publish("proposal_current", "proposal", None).await?;
    let plan = f.plan("R2", proposal).await?;
    f.scope(&plan).await?;
    let before = f.read().await?;
    let projection = shadow_projection(&f, &plan);
    let shadow = record_shadow(&f, "shadow-R2", &projection, &projection, true).await?;
    let proof = release_proof(&f, &shadow, None).await?;
    let mut tx = f.pool.begin().await?;
    admission::enable_admission_tx(&mut tx, shadow.admission_revision, &proof).await?;
    tx.commit().await?;
    // Scores/counts stay the same while one source edge disappears.
    let mut missing = projection.clone();
    missing["obligations"][0]["criteria"][0]["source_issue_ids"] = json!([]);
    let mut aborted = f.pool.begin().await?;
    let failed = admission::record_shadow_result_tx(
        &mut aborted,
        f.run,
        "shadow-R3",
        &projection,
        &missing,
        true,
    )
    .await?;
    assert_eq!((&*failed.status, &*failed.decision), ("fail", "hold"));
    assert!(!admission::readback_conn(&mut aborted).await?.enabled);
    aborted.rollback().await?;
    assert!(admission::readback(&f.pool).await?.enabled);
    let failed = record_shadow(&f, "shadow-R3", &projection, &missing, true).await?;
    assert_eq!(failed.mismatch_dimensions, vec!["obligations"]);
    let closed = admission::readback(&f.pool).await?;
    assert!(!closed.enabled);
    assert!(closed.proof_reference.is_none());
    assert!(admission::check_admission(&f.pool, Some(1)).await.is_err());
    admission::check_admission(&f.pool, None).await?;
    assert_eq!(f.read().await?, before);
    let preserved: String =
        sqlx::query_scalar("SELECT workflow_snapshot_json FROM runs WHERE id=?")
            .bind(f.run.to_string())
            .fetch_one(&f.pool)
            .await?;
    assert_eq!(preserved, frozen);
    f.pool.close().await;
    f.pool = db::pool::create_pool(&url).await?;
    assert_eq!(admission::readback(&f.pool).await?, closed);
    assert_eq!(
        admission::read_shadow(&f.pool, &failed.shadow_id).await?,
        Some(failed)
    );
    let mut tx = f.pool.begin().await?;
    assert!(matches!(
        admission::enable_admission_tx(&mut tx, closed.revision, &proof)
            .await
            .unwrap_err()
            .downcast_ref(),
        Some(admission::AdmissionError::InvalidProof)
    ));
    tx.rollback().await?;
    // A standalone access failure also closes an otherwise equal projection.
    let denied = record_shadow(&f, "shadow-R4", &projection, &projection, false).await?;
    assert_eq!((&*denied.status, &*denied.decision), ("fail", "hold"));
    assert_eq!(denied.mismatch_dimensions, vec!["source_access"]);
    Ok(())
}

#[tokio::test]
async fn review_context_same_issue_and_decision_ids_in_two_runs_remain_isolated() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let url = format!(
        "sqlite://{}?mode=rwc",
        directory.path().join("isolated.db").display()
    );
    let first = Fixture::seed(&url).await?;
    let second = Fixture::seed(&url).await?;
    let first_proposal = first
        .publish("proposal_current", "same proposal bytes", None)
        .await?;
    let second_proposal = second
        .publish("proposal_current", "same proposal bytes", None)
        .await?;
    assert_eq!(first_proposal.source_sha256, second_proposal.source_sha256);
    let first_plan = first.plan("same-review-pass", first_proposal).await?;
    let second_plan = second.plan("same-review-pass", second_proposal).await?;
    first.scope(&first_plan).await?;
    second.scope(&second_plan).await?;
    let mut tx = first.pool.begin().await?;
    reviews::record_author_answers_tx(&mut tx, first.run, "source-R1", &["merged".into()]).await?;
    tx.commit().await?;
    let first_decision = first.decision(
        &first_plan,
        0,
        "same-decision-id",
        None,
        &[("c0", CriterionStatus::Verified)],
    );
    first.deliver(&first_decision).await?;
    let second_decision = second.decision(
        &second_plan,
        0,
        "same-decision-id",
        None,
        &[("c0", CriterionStatus::Open)],
    );
    second.deliver(&second_decision).await?;
    let first_state = first.read().await?;
    let second_state = second.read().await?;
    assert_eq!(first_state.answered_item_count, 1);
    assert_eq!(second_state.answered_item_count, 0);
    assert_eq!(first_state.decisions.len(), 1);
    assert_eq!(second_state.decisions.len(), 1);
    assert_eq!(first_state.items[0].status, ReviewItemStatus::Unverified);
    assert_eq!(second_state.items[0].status, ReviewItemStatus::Open);
    assert_ne!(
        first_state.decisions[0].publication.run_id,
        second_state.decisions[0].publication.run_id
    );
    let mut crossed = first_plan.clone();
    crossed.review_pass_id = "cross-run-attempt".into();
    crossed.items[0].criteria[0].sources[0].source =
        second_plan.items[0].criteria[0].sources[0].source.clone();
    assert!(
        first.scope(&crossed).await.is_err(),
        "matching names, IDs, generations and hashes do not authorize a foreign run"
    );
    Ok(())
}

#[tokio::test]
async fn review_measurements_replay_preserves_calls_and_bounded_delivery_percentiles() -> Result<()>
{
    use db::repos::review_context::measurements::{observe_delivery, CallResult, ProviderCall};
    let f = Fixture::seed("sqlite::memory:").await?;
    let DecisionIssuer::Reviewer { agent_execution_id } = &f.owners[0] else {
        unreachable!()
    };
    let call = ProviderCall {
        run_id: f.run,
        agent_execution_id: agent_execution_id.parse()?,
        review_pass_id: Some("pass1".into()),
        input_generation: Some(12),
    };
    call.begin(&f.pool, "primary").await?;
    call.confirm_send(&f.pool,"primary",1,"prompt_flushed",None).await?;
    call.confirm_send(&f.pool,"primary",1,"prompt_flushed",None).await?;
    assert!(call.confirm_send(&f.pool,"primary",2,"adapter_result",None).await.is_err());
    let response = || CallResult {
        duration_us: Some(23),
        send_state: "sent", sent_at_us: Some(1), send_evidence: Some("prompt_flushed"),
        provider_status: "completed".into(),
        input_tokens: Some(6),
        output_tokens: Some(5),
        cached_input_tokens: None,
    };
    call.finish(&f.pool, "primary", response(),None).await?;
    assert!(call.begin(&f.pool, "primary").await.is_err());
    assert!(call.finish(&f.pool, "primary", response(),None).await.is_err());
    call.begin(&f.pool, "repair-1").await?;
    let observed = db::repos::review_context::readback_json(&f.pool, f.run).await?;
    let usage = &observed["provider_usage"];
    assert_eq!(usage["dispatch_attempt_count"], 2);
    assert_eq!(usage["call_count"], 1);
    assert_eq!(usage["unknown_send_count"], 1);
    assert_eq!(usage["output_tokens"], 5);
    assert_eq!(usage["timed_calls"], 1);
    assert_eq!(usage["cached_input_reported_calls"], 0);
    for duration in 1..=260 {
        observe_delivery(
            &f.pool,
            f.run,
            &f.stage,
            &format!("release-{duration}"),
            Some(0),
            duration,
            "released",
        )
        .await?;
    }
    observe_delivery(
        &f.pool,
        f.run,
        &f.stage,
        "release-1",
        Some(0),
        1,
        "released",
    )
    .await?;
    observe_delivery(
        &f.pool,
        f.run,
        &f.stage,
        "release-260",
        Some(0),
        260,
        "released",
    )
    .await?;
    observe_delivery(
        &f.pool,
        f.run,
        &f.stage,
        "denied",
        Some(260),
        380,
        "release_hold",
    )
    .await?;
    let distribution = db::repos::review_context::readback_json(&f.pool, f.run).await?
        ["delivery_distribution"]
        .clone();
    assert_eq!(distribution["sample_count"], 256);
    assert_eq!(distribution["released"], json!({"count":255,"p95_us":248}));
    assert_eq!(distribution["held"], json!({"count":1,"p95_us":120}));
    Ok(())
}
