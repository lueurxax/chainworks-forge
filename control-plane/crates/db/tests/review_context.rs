use anyhow::Result;
use db::repos::review_context as reviews;
use domain::{
    ids::{AgentExecutionId, IdeaId, RunId, StageExecutionId},
    review_context::*,
};
use serde_json::json;
use sqlx::PgPool;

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
    pool: PgPool,
    run: RunId,
    stage: String,
    owners: Vec<DecisionIssuer>,
}

impl Fixture {
    async fn seed(url: &str) -> Result<Self> {
        let pool = crate::pg_fixture::registered(url).await?;
        let run = RunId::new();
        let idea = IdeaId::new().to_string();
        let stage = StageExecutionId::new().to_string();
        sqlx::query("INSERT INTO ideas(id,title,body,created_at) VALUES ($1,'test','test','now')")
            .bind(&idea)
            .execute(&pool)
            .await?;
        sqlx::query("INSERT INTO runs(id,idea_id,status,workflow_id,workflow_title,workspace_root,artifact_root,started_at,current_state) VALUES ($1,$2,'running','wf','wf','unused','unused','now','review')")
            .bind(run.to_string()).bind(idea).execute(&pool).await?;
        sqlx::query("INSERT INTO stage_executions(id,run_id,stage_id,label,status,started_at) VALUES ($1,$2,'review','review','running','now')")
            .bind(&stage).bind(run.to_string()).execute(&pool).await?;
        let mut owners = Vec::new();
        for i in 0..3 {
            let id = AgentExecutionId::new().to_string();
            sqlx::query("INSERT INTO agent_executions(id,stage_execution_id,owner_id,agent_id,provider,status,started_at) VALUES ($1,$2,$3,$4,'fixture','completed','now')")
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
        use db::repos::workflow_outputs::{self, CommitOutputs};
        let base = workflow_outputs::current_generation(&self.pool, self.run).await?;
        let key = format!("fixture-{}", base+1);
        let agent = match issuer {
            Some(DecisionIssuer::Reviewer { agent_execution_id }) => {
                let role: String = sqlx::query_scalar(
                    "UPDATE agent_executions SET status='running'
                     WHERE id=$1 AND stage_execution_id=$2 RETURNING agent_id",
                ).bind(agent_execution_id).bind(&self.stage).fetch_one(&self.pool).await?;
                let payload = json!({
                    "task_name":"review","agent_id":role,"stage_id":"review","run_id":self.run,
                    "stage_execution_id":self.stage,"task_inputs":[],"task_outputs":[name],
                    "workflow_data_plane":"forge_api_v1","workflow_output_generation":base,
                    "workflow_output_execution":agent_execution_id,
                    "p058_claimed":{"agent_execution_id":agent_execution_id,"artifact_claim_key":{
                        "run_id":self.run,"owner_kind":"stage_execution","owner_id":self.stage,
                        "stage_execution_id":self.stage,"agent_execution_id":agent_execution_id,
                        "source_work_item_id":key
                    }}
                });
                sqlx::query("INSERT INTO work_items(id,kind,payload_json,status,run_id,stage_id,attempt_count,created_at,scheduled_at)
                    VALUES($1,'invoke_agent',$2,'running',$3,'review',1,'now','now')")
                    .bind(&key).bind(payload.to_string()).bind(self.run.to_string()).execute(&self.pool).await?;
                sqlx::query("INSERT INTO artifact_source_generation_claims
                    (run_id,owner_id,stage_execution_id,agent_execution_id,source_work_item_id,created_at,updated_at)
                    VALUES($1,$2,$2,$3,$4,'now','now')")
                    .bind(self.run.to_string()).bind(&self.stage).bind(agent_execution_id).bind(&key)
                    .execute(&self.pool).await?;
                Some(agent_execution_id.as_str())
            }
            _ => None,
        };
        let outputs = std::collections::BTreeMap::from([(name.to_owned(), body.to_owned())]);
        let generation = workflow_outputs::commit(&self.pool,&CommitOutputs {
            run_id:self.run,stage_execution_id:&self.stage,agent_execution_id:agent,
            expected_generation:base,idempotency_key:&key,inputs:&[],outputs:&outputs,
        }).await?;
        if let Some(id) = agent {
            sqlx::query("UPDATE artifact_source_generation_claims SET claim_state='closed',closed_at='now'
                WHERE run_id=$1 AND source_work_item_id=$2 AND agent_execution_id=$3")
                .bind(self.run.to_string()).bind(&key).bind(id).execute(&self.pool).await?;
            sqlx::query("UPDATE work_items SET status='completed',completed_at=clock_timestamp()::text WHERE id=$1")
                .bind(&key).execute(&self.pool).await?;
            sqlx::query("UPDATE agent_executions SET status='completed' WHERE id=$1")
                .bind(id).execute(&self.pool).await?;
        }
        let hash = db::evidence_spool::sha256_hex(body.as_bytes());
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
        "{}",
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
    f.pool = crate::pg_fixture::registered(&url).await?;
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
    f.pool = crate::pg_fixture::registered(&url).await?;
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
    f.pool = crate::pg_fixture::registered(&url).await?;
    assert_eq!(f.read().await?, before);
    let stored: String =
        sqlx::query_scalar("SELECT payload_json FROM review_item_revisions WHERE run_id=$1")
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
    let f = Fixture::seed("").await?;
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
    let f = Fixture::seed("").await?;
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
    let f = Fixture::seed("").await?;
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
    sqlx::query("UPDATE agent_executions SET status='running' WHERE id=$1")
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
    sqlx::query("INSERT INTO work_items(id,kind,payload_json,status,run_id,stage_id,created_at,scheduled_at) VALUES ($1,'invoke_agent',$2,'running',$3,'review','now','now')")
        .bind(agent_execution_id).bind(payload.to_string()).bind(f.run.to_string()).execute(&f.pool).await?;
    sqlx::query("INSERT INTO artifact_source_generation_claims(run_id,owner_id,stage_execution_id,agent_execution_id,source_work_item_id,created_at,updated_at) VALUES ($1,$2,$2,$3,$3,'now','now')")
        .bind(f.run.to_string()).bind(&f.stage).bind(agent_execution_id).execute(&f.pool).await?;
    let reject_review_event=crate::pg_fixture::WriteProbe::install(&f.pool,"publication_guards","INSERT",
        "NEW.relation='control_review_item_events'","RAISE EXCEPTION 'fixture event failure'").await?;
    assert!(f.accept(&decision, &publication).await.is_err());
    let rolled_back = f.read().await?;
    assert!(rolled_back.decisions.is_empty());
    assert!(rolled_back.history.is_empty());
    assert_eq!(rolled_back.verified_item_count, 0);
    reject_review_event.remove()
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
    let f = Fixture::seed("").await?;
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
    let f = Fixture::seed("").await?;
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
        "{}",
        dir.path().join("admission.db").display()
    );
    let mut f = Fixture::seed(&url).await?;
    let frozen=json!({"execution":{"review_context_contract_version":1,"artifact_transport":"versioned_api"}}).to_string();
    sqlx::query("UPDATE runs SET workflow_snapshot_json=$1 WHERE id=$2")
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
        sqlx::query_scalar("SELECT workflow_snapshot_json FROM runs WHERE id=$1")
            .bind(f.run.to_string())
            .fetch_one(&f.pool)
            .await?;
    assert_eq!(preserved, frozen);
    f.pool.close().await;
    f.pool = crate::pg_fixture::registered(&url).await?;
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
        "{}",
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
    let f = Fixture::seed("").await?;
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

#[tokio::test]
async fn accepted_list_index_tracks_scope_acceptance_and_rolls_back() -> Result<()> {
    let f=Fixture::seed("").await?;
    let proposal=f.publish("proposal_current","proposal",None).await?;
    let plan=f.plan("list-pass",proposal).await?;
    let exists:bool=sqlx::query_scalar("SELECT to_regclass('forge.review_storage_accepted_items') IS NOT NULL").fetch_one(&f.pool).await?;
    assert!(exists,"accepted-only list index is required independently of FTS");
    f.scope(&plan).await?;
    let rows:Vec<(String,String,i64,String)>=sqlx::query_as("SELECT source_review_pass_id,item_id,proposal_generation,status FROM review_storage_accepted_items WHERE run_id=$1").bind(f.run.to_string()).fetch_all(&f.pool).await?;
    assert_eq!(rows,vec![("source-R1".into(),"merged".into(),1,"unverified".into())]);
    Ok(())
}

#[tokio::test]
async fn mandatory_list_is_indexed_authorized_and_tracks_accepted_status_without_fts() -> Result<()> {
    use db::{repos::review_source_access::{self as access,Recipient,PolicyRule},review_storage::accepted_list::{self,ListRequest}};
    let f=Fixture::seed("").await?;
    let proposal=f.publish("proposal_current","proposal",None).await?;
    let mut plan=f.plan("list-pass",proposal).await?;
    let secret=f.publish("list_secret",r#"{"issues":["one","two","three"]}"#,None).await?;
    let mut item=plan.items[0].clone();item.item_id="secret".into();
    for criterion in &mut item.criteria {
        for evidence in &mut criterion.sources {evidence.source=secret.clone();}
        for issue in &mut criterion.source_issue_ids {issue.source=secret.clone();}
    }
    let assignments=plan.assignments.clone().into_iter().map(|mut a|{a.item_id="secret".into();a});
    plan.assignments.extend(assignments);plan.items.push(item);
    f.scope(&plan).await?;
    let bob=Recipient::Principal{run_id:f.run,principal_id:"bob".into()};
    access::configure(&f.pool,f.run,0,&[PolicyRule{recipient:bob.clone(),source_name:"list_secret".into(),allowed:false}]).await?;
    let request=ListRequest{scope:Some("source-R1".into()),review_pass_id:Some("list-pass".into()),generation:Some(1),status:None,limit:1,after:None};
    let page=accepted_list::list(&f.pool,&bob,&request).await?;
    assert_eq!(page.items.len(),1);assert_eq!(page.items[0].item.item_id,"merged");assert!(page.next_after.is_none(),"denied rows must not create visible pagination");
    let decision=f.decision(&plan,0,"open-list",None,&[("c0",CriterionStatus::Open)]);
    f.deliver(&decision).await?;
    let page=accepted_list::list(&f.pool,&bob,&ListRequest{status:Some("open".into()),..request.clone()}).await?;
    assert_eq!(page.items.len(),1);assert_eq!(page.items[0].status,"open");
    assert!(accepted_list::list(&f.pool,&bob,&ListRequest{status:Some("verified".into()),..request.clone()}).await?.items.is_empty());
    // The full promised filter tuple must use the dedicated B-tree.
    let plans:Vec<String>=sqlx::query_scalar("EXPLAIN (ANALYZE, COSTS OFF)
        SELECT item_id FROM review_storage_accepted_items WHERE run_id=$1 AND source_review_pass_id=$2
         AND review_pass_id=$3 AND proposal_generation=$4 AND status=$5 ORDER BY item_id,item_revision LIMIT 2")
        .bind(f.run.to_string()).bind("source-R1").bind("list-pass").bind(1_i64).bind("open").fetch_all(&f.pool).await?;
    assert!(plans.iter().any(|row|row.contains("control_accepted_filtered"))
        && plans.iter().any(|row|row.contains("Index Cond") && row.contains("proposal_generation") && row.contains("status")),"{plans:?}");
    // An unaccepted plan in a rolled-back writer must never enter the list.
    let mut next=plan.clone();next.review_pass_id="unaccepted".into();
    let mut tx=f.pool.begin().await?;reviews::accept_scope_plan_tx(&mut tx,&next).await?;tx.rollback().await?;
    let page=accepted_list::list(&f.pool,&bob,&ListRequest{review_pass_id:Some("unaccepted".into()),generation:None,..request}).await?;
    assert!(page.items.is_empty());
    Ok(())
}

async fn rebuild_memberships(f: &Fixture) -> Result<()> {
    let mut tx = db::writer::begin_repository_transaction(
        &f.pool, "review_storage.normalize_accepted_list",
    ).await?;
    let run = f.run.to_string();
    let removed = sqlx::query("DELETE FROM review_storage_accepted_items WHERE run_id=$1")
        .bind(&run).execute(&mut **tx).await?;
    assert!(removed.rows_affected() > 0);
    let plans: Vec<(String, String)> = sqlx::query_as(
        "SELECT source_review_pass_id,review_pass_id FROM review_scope_plans WHERE run_id=$1",
    ).bind(&run).fetch_all(&mut **tx).await?;
    for (source, pass) in plans {
        reviews::rebuild_accepted_plan_tx(&mut tx, f.run, &source, &pass).await?;
    }
    tx.commit().await?;
    restore_legacy_memberships(&f.pool).await?;
    Ok(())
}

#[tokio::test]
async fn mandatory_list_migration_rebuilds_accepted_provenance_and_status() -> Result<()> {
    use db::{repos::review_source_access::Recipient,review_storage::accepted_list::{self,ListRequest}};
    let f=Fixture::seed("").await?;
    let proposal=f.publish("proposal_current","proposal",None).await?;
    let plan=f.plan("upgrade-pass",proposal).await?;f.scope(&plan).await?;
    let decision=f.decision(&plan,0,"upgrade-open",None,&[("c0",CriterionStatus::Open)]);
    f.deliver(&decision).await?;
    let reader=Recipient::Principal{run_id:f.run,principal_id:"reader".into()};
    let request=ListRequest{limit:10,..Default::default()};
    let before=accepted_list::list(&f.pool,&reader,&request).await?;
    rebuild_memberships(&f).await?;
    let progress = reviews::accepted_list_normalization::step(&f.pool, 32).await?;
    assert_eq!(progress.held, 0);
    assert!(progress.complete);
    let after=accepted_list::list(&f.pool,&reader,&request).await?;
    assert_eq!(after.items.len(),1);assert_eq!(after.items[0].status,"open");
    let mut before_sources=before.items[0].sources.iter().map(serde_json::to_string).collect::<std::result::Result<Vec<_>,_>>()?;
    let mut after_sources=after.items[0].sources.iter().map(serde_json::to_string).collect::<std::result::Result<Vec<_>,_>>()?;
    before_sources.sort();after_sources.sort();assert_eq!(before_sources,after_sources);
    Ok(())
}

#[tokio::test]
async fn mandatory_list_aggregate_inherits_canonical_decision_status_and_sources() -> Result<()> {
    use db::{repos::review_source_access::{self as access,Recipient,PolicyRule},review_storage::accepted_list::{self,ListRequest}};
    let f=Fixture::seed("").await?;
    let proposal=f.publish("proposal_current","proposal",None).await?;
    let plan=f.plan("reviewed",proposal).await?;f.scope(&plan).await?;
    let mut publications=Vec::new();
    for (owner,criteria) in [(0,vec![("c0",CriterionStatus::Verified)]),(1,vec![("c0",CriterionStatus::Verified),("c1",CriterionStatus::Verified)]),(2,vec![("c2",CriterionStatus::Verified)])] {
        let decision=f.decision(&plan,owner,&format!("verified-{owner}"),None,&criteria);
        publications.push(f.deliver(&decision).await?.1);
    }
    let mut aggregate=plan.clone();aggregate.review_pass_id="accepted:reviewed".into();aggregate.assignments.clear();f.scope(&aggregate).await?;
    let canonical=reviews::readback(&f.pool,f.run).await?;
    assert_eq!(canonical.passes[0].verified_item_count,1);
    let reader=Recipient::Principal{run_id:f.run,principal_id:"reader".into()};
    let request=ListRequest{review_pass_id:Some("accepted:reviewed".into()),status:Some("verified".into()),limit:10,..Default::default()};
    let page=accepted_list::list(&f.pool,&reader,&request).await?;
    assert_eq!(page.items.len(),1,"mandatory list must inherit canonical aggregate status");
    for source in &publications{assert!(page.items[0].sources.contains(source),"status provenance missing");}
    rebuild_memberships(&f).await?;
    let progress = reviews::accepted_list_normalization::step(&f.pool, 32).await?;
    assert_eq!(progress.held, 0);
    assert!(progress.complete);
    let rebuilt=accepted_list::list(&f.pool,&reader,&request).await?;
    assert_eq!(rebuilt.items.len(),1,"aggregate status must survive index backfill");
    for source in &publications{assert!(rebuilt.items[0].sources.contains(source),"rebuilt status provenance missing");}
    access::configure(&f.pool,f.run,0,&[PolicyRule{recipient:reader.clone(),source_name:publications[0].name.clone(),allowed:false}]).await?;
    assert!(accepted_list::list(&f.pool,&reader,&request).await?.items.is_empty());
    Ok(())
}

#[tokio::test]
async fn normalized_list_repeated_memberships_bound_source_graph_work() -> Result<()> {
    use db::{
        repos::review_source_access::Recipient,
        review_storage::accepted_list::{self, ListRequest},
    };
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    };

    let f = Fixture::seed("").await?;
    let proposal = f.publish("proposal_current", "proposal", None).await?;
    let mut plan = f.plan("pass-00", proposal).await?;
    for pass in 0..12 {
        plan.review_pass_id = format!("pass-{pass:02}");
        f.scope(&plan).await?;
    }
    let reader = Recipient::Principal {
        run_id: f.run,
        principal_id: "reader".into(),
    };
    let before=crate::pg_fixture::work(&f.pool).await?;
    let single = accepted_list::list(
        &f.pool,
        &reader,
        &ListRequest {
            review_pass_id: Some("pass-00".into()),
            limit: 100,
            ..Default::default()
        },
    )
    .await?;
    assert_eq!(single.items.len(), 1);
    let middle=crate::pg_fixture::work(&f.pool).await?;
    let single_steps=middle-before;
    let repeated = accepted_list::list(
        &f.pool,
        &reader,
        &ListRequest {
            limit: 100,
            ..Default::default()
        },
    )
    .await?;
    let repeated_steps=crate::pg_fixture::work(&f.pool).await?-middle;
    assert!(single_steps>0 && repeated_steps>0);
    assert_eq!(repeated.items.len(), 12);
    for (pass, item) in repeated.items.iter().enumerate() {
        assert_eq!(item.review_pass_id, format!("pass-{pass:02}"));
        assert_eq!(item.item, single.items[0].item);
        assert_eq!(item.sources, single.items[0].sources);
    }
    assert!(repeated.next_after.is_none());
    eprintln!(
        "accepted-list PostgreSQL scans and tuples: single={single_steps}, repeated={repeated_steps}"
    );
    assert!(
        repeated_steps <= single_steps * 4,
        "repeated memberships multiplied source-graph SQL work: single={single_steps}, repeated={repeated_steps}"
    );
    Ok(())
}

#[tokio::test]
async fn normalized_list_shared_revision_keeps_membership_authority_and_status() -> Result<()> {
    use db::{
        repos::review_source_access::{self as access, PolicyRule, Recipient},
        review_storage::accepted_list::{self, ListRequest},
    };
    let f = Fixture::seed("").await?;
    let proposal = f.publish("proposal_current", "proposal", None).await?;
    let mut plan = f.plan("pass-00", proposal).await?;
    f.scope(&plan).await?;
    let secret = f
        .publish("private_proposal", "private proposal", None)
        .await?;
    plan.review_pass_id = "pass-01".into();
    plan.reviewed_proposal = secret;
    f.scope(&plan).await?;
    sqlx::query(
        "UPDATE review_storage_accepted_items SET status='open' WHERE review_pass_id='pass-01'",
    )
    .execute(&f.pool)
    .await?;
    let reader = Recipient::Principal {
        run_id: f.run,
        principal_id: "reader".into(),
    };
    let request = ListRequest {
        limit: 100,
        ..Default::default()
    };
    let page = accepted_list::list(&f.pool, &reader, &request).await?;
    assert_eq!(page.items.len(), 2);
    assert_eq!(page.items[0].item, page.items[1].item);
    assert_ne!(page.items[0].sources, page.items[1].sources);
    assert_eq!(page.items[0].status, "unverified");
    assert_eq!(page.items[1].status, "open");
    access::configure(
        &f.pool,
        f.run,
        0,
        &[PolicyRule {
            recipient: reader.clone(),
            source_name: "private_proposal".into(),
            allowed: false,
        }],
    )
    .await?;
    let page = accepted_list::list(&f.pool, &reader, &request).await?;
    assert_eq!(
        page.items.len(),
        1,
        "canonical identity cannot grant another pass's sources"
    );
    assert_eq!(page.items[0].review_pass_id, "pass-00");
    assert!(page.next_after.is_none());
    Ok(())
}

#[tokio::test]
async fn normalized_list_shared_sources_preserve_authorization_walk_limits() -> Result<()> {
    use db::{
        repos::review_source_access::Recipient,
        review_storage::accepted_list::{self, ListRequest},
    };
    let f = Fixture::seed("").await?;
    let proposal = f.publish("proposal_current", "proposal", None).await?;
    let mut plan = f.plan("pass-00", proposal.clone()).await?;
    f.scope(&plan).await?;
    plan.review_pass_id = "pass-01".into();
    f.scope(&plan).await?;
    sqlx::query(
        "UPDATE review_storage_accepted_items SET sources_json=$1 WHERE review_pass_id='pass-01'",
    )
    .bind(serde_json::to_string(&vec![proposal; 1025])?)
    .execute(&f.pool)
    .await?;
    let reader = Recipient::Principal {
        run_id: f.run,
        principal_id: "reader".into(),
    };
    let page = accepted_list::list(
        &f.pool,
        &reader,
        &ListRequest {
            limit: 1,
            ..Default::default()
        },
    )
    .await?;
    assert_eq!(
        page.items.len(),
        1,
        "positive source reuse must retain the graph walk bound"
    );
    assert_eq!(page.items[0].review_pass_id, "pass-00");
    assert!(page.next_after.is_none());
    Ok(())
}

#[tokio::test]
async fn normalized_list_repeated_revision_keeps_each_membership_digest() -> Result<()> {
    use db::{
        repos::review_source_access::Recipient,
        review_storage::{
            accepted_list::{self, ListRequest},
            StorageError,
        },
    };
    let f = Fixture::seed("").await?;
    let proposal = f.publish("proposal_current", "proposal", None).await?;
    let mut plan = f.plan("pass-00", proposal).await?;
    f.scope(&plan).await?;
    plan.review_pass_id = "pass-01".into();
    f.scope(&plan).await?;
    sqlx::query(
        "UPDATE review_storage_accepted_items SET revision_sha256=$1 WHERE review_pass_id='pass-01'",
    )
    .bind("0".repeat(64))
    .execute(&f.pool)
    .await?;
    let reader = Recipient::Principal {
        run_id: f.run,
        principal_id: "reader".into(),
    };
    let error = accepted_list::list(
        &f.pool,
        &reader,
        &ListRequest {
            limit: 100,
            ..Default::default()
        },
    )
    .await
    .expect_err("an earlier valid membership cannot cover a later wrong digest");
    assert!(
        matches!(
            error.downcast_ref::<StorageError>(),
            Some(StorageError::Integrity)
        ),
        "{error:?}"
    );
    Ok(())
}

#[tokio::test]
async fn normalized_list_rechecks_policy_after_materializing_repeated_memberships() -> Result<()> {
    use db::{
        repos::review_source_access::{AccessError, PolicyRule, Recipient},
        review_storage::accepted_list::{self, ListRequest},
        writer::begin_repository_transaction,
    };
    use std::time::Duration;
    let temp = tempfile::tempdir()?;
    let path = temp.path().join("list.sqlite");
    let f = Fixture::seed(&format!("{}", path.display())).await?;
    let proposal = f.publish("proposal_current", "proposal", None).await?;
    let mut plan = f.plan("pass-00", proposal).await?;
    for pass in 0..12 {
        plan.review_pass_id = format!("pass-{pass:02}");
        f.scope(&plan).await?;
    }
    let reader = Recipient::Principal {
        run_id: f.run,
        principal_id: "reader".into(),
    };
    let observer = crate::pg_fixture::server().await?;
    let mut barrier = observer.begin().await?;
    sqlx::query("LOCK TABLE public.workflow_output_versions IN ACCESS EXCLUSIVE MODE")
        .execute(&mut *barrier).await?;
    let pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()").fetch_one(&mut *barrier).await?;
    let pool = f.pool.clone();
    let recipient = reader.clone();
    let list = tokio::spawn(async move {
        accepted_list::list(
            &pool,
            &recipient,
            &ListRequest {
                limit: 100,
                ..Default::default()
            },
        )
        .await
    });
    // The page has a repeatable-read snapshot and has materialized
    // memberships. Stop it at the first positive source check.
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let waiting: bool = sqlx::query_scalar("SELECT EXISTS(SELECT FROM pg_locks
                WHERE NOT granted AND relation='public.workflow_output_versions'::regclass
                AND mode='AccessShareLock' AND $1=ANY(pg_blocking_pids(pid)))")
                .bind(pid).fetch_one(&observer).await?;
            if waiting { break anyhow::Ok(()); }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }).await??;
    let mut held = begin_repository_transaction(&f.pool, "review_storage.search_snapshot").await?;
    let rules = serde_json::to_string(&[PolicyRule {
        recipient: reader,
        source_name: "review_sources".into(),
        allowed: false,
    }])?;
    sqlx::query("INSERT INTO review_source_access_policies(run_id,version,rules_json,updated_at) VALUES($1,1,$2,'now')")
        .bind(f.run.to_string()).bind(rules).execute(&mut **held).await?;
    held.commit().await?;
    barrier.rollback().await?;
    match list.await? {
        Ok(page) => assert!(page.items.is_empty() && page.next_after.is_none(),
            "revoked sources escaped the release barrier"),
        Err(e) => assert!(matches!(e.downcast_ref::<AccessError>(), Some(AccessError::NotFound))
            || e.to_string()=="search_snapshot_expired", "{e:#}"),
    }
    observer.close().await;
    Ok(())
}

#[tokio::test]
async fn normalized_list_resolves_same_item_id_in_two_origins_without_body_copies() -> Result<()> {
    use db::{
        repos::review_source_access::Recipient,
        review_storage::accepted_list::{self, ListRequest},
    };
    use sqlx::Row;

    let f = Fixture::seed("").await?;
    let proposal = f.publish("proposal_current", "proposal", None).await?;
    let a = f.plan("membership", proposal.clone()).await?;
    let mut b = f.plan("membership", proposal).await?;
    b.source_review_pass_id = "source-R2".into();
    b.items[0].source_review_pass_id = b.source_review_pass_id.clone();
    f.scope(&a).await?;
    f.scope(&b).await?;

    let reader = Recipient::Principal {
        run_id: f.run,
        principal_id: "reader".into(),
    };
    let mut request = ListRequest {
        limit: 1,
        ..Default::default()
    };
    let page = accepted_list::list(&f.pool, &reader, &request).await?;
    assert_eq!(page.items[0].item, a.items[0]);
    request.after = Some(page.next_after.expect("second membership"));
    let page = accepted_list::list(&f.pool, &reader, &request).await?;
    assert_eq!(page.items[0].item, b.items[0]);
    assert!(page.next_after.is_none());
    for plan in [a, b] {
        let row = sqlx::query(
            "SELECT * FROM review_storage_accepted_items WHERE source_review_pass_id=$1",
        )
        .bind(plan.source_review_pass_id)
        .fetch_one(&f.pool)
        .await?;
        let body = serde_json::to_string(&plan.items[0])?;
        assert!(
            !(0..row.len()).any(|i| row.try_get::<String, _>(i).ok().as_ref() == Some(&body)),
            "new accepted-list membership retained a duplicate revision body"
        );
    }
    Ok(())
}

#[tokio::test]
async fn normalized_list_holds_original_source_bytes_through_decision_upserts() -> Result<()> {
    use db::{
        repos::review_source_access::Recipient,
        review_storage::accepted_list::{self, ListRequest},
    };
    let f = Fixture::seed("").await?;
    let proposal = f.publish("proposal_current", "proposal", None).await?;
    let plan = f.plan("membership", proposal.clone()).await?;
    f.scope(&plan).await?;
    let legacy = serde_json::to_string(&plan.items[0])?;
    // A real, valid proposal was retained, but the evidence dependencies were lost.
    let bad_sources = serde_json::to_string(&vec![proposal])?;
    sqlx::query("UPDATE review_storage_accepted_items SET legacy_item_json=$1,revision_sha256=NULL,sources_json=$2")
        .bind(&legacy).bind(&bad_sources).execute(&f.pool).await?;
    let reader = Recipient::Principal {
        run_id: f.run,
        principal_id: "reader".into(),
    };
    let request = ListRequest {
        limit: 1,
        ..Default::default()
    };
    assert!(accepted_list::list(&f.pool, &reader, &request)
        .await?
        .items
        .is_empty());
    let decision = f.decision(&plan, 0, "update", None, &[("c0", CriterionStatus::Open)]);
    let source = f
        .publish(
            "reviewer_output",
            &json!({"review_item_decisions":[decision]}).to_string(),
            Some(&decision.issuer),
        )
        .await?;
    assert!(f
        .accept(&decision, &source)
        .await
        .unwrap_err()
        .to_string()
        .contains("accepted_list_revision_integrity"));
    let progress = reviews::accepted_list_normalization::step(&f.pool, 2).await?;
    assert_eq!(
        (progress.examined, progress.held, progress.complete),
        (1, 1, true)
    );
    assert!(f
        .accept(&decision, &source)
        .await
        .unwrap_err()
        .to_string()
        .contains("accepted_list_revision_integrity"));
    let held: (String,String,String,String) = sqlx::query_as(
        "SELECT legacy_item_json,sources_json,status,normalization_error FROM review_storage_accepted_items WHERE revision_sha256 IS NULL"
    ).fetch_one(&f.pool).await?;
    assert_eq!(
        held,
        (
            legacy,
            bad_sources,
            "unverified".into(),
            "membership_sources".into()
        )
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM review_item_decisions")
            .fetch_one(&f.pool)
            .await?,
        0
    );
    Ok(())
}

#[tokio::test]
async fn normalized_list_verifies_valid_pending_row_before_replacing_decision_sources() -> Result<()>
{
    let f = Fixture::seed("").await?;
    let proposal = f.publish("proposal_current", "proposal", None).await?;
    let plan = f.plan("membership", proposal).await?;
    f.scope(&plan).await?;
    sqlx::query("UPDATE review_storage_accepted_items SET legacy_item_json=$1,revision_sha256=NULL")
        .bind(serde_json::to_string(&plan.items[0])?)
        .execute(&f.pool)
        .await?;
    let decision = f.decision(&plan, 0, "update", None, &[("c0", CriterionStatus::Open)]);
    let (_, source) = f.deliver(&decision).await?;
    let (body,status,sources): (String,String,String) = sqlx::query_as(
        "SELECT legacy_item_json,status,sources_json FROM review_storage_accepted_items WHERE revision_sha256 IS NOT NULL AND normalization_error IS NULL"
    ).fetch_one(&f.pool).await?;
    assert!(body.is_empty());
    assert_eq!(status, "open");
    assert!(serde_json::from_str::<Vec<SourceReference>>(&sources)?.contains(&source));
    Ok(())
}

#[tokio::test]
async fn normalized_list_checks_current_recipient_before_revision_integrity() -> Result<()> {
    use db::{
        repos::review_source_access::{self as access, PolicyRule, Recipient},
        review_storage::{
            accepted_list::{self, ListRequest},
            StorageError,
        },
    };
    let f = Fixture::seed("").await?;
    let proposal = f.publish("proposal_current", "proposal", None).await?;
    let mut plan = f.plan("membership", proposal).await?;
    plan.assignments.clear();
    f.scope(&plan).await?;
    let denied = Recipient::Principal {
        run_id: f.run,
        principal_id: "denied".into(),
    };
    let allowed = Recipient::Principal {
        run_id: f.run,
        principal_id: "allowed".into(),
    };
    let request = ListRequest {
        limit: 1,
        ..Default::default()
    };
    assert_eq!(
        accepted_list::list(&f.pool, &denied, &request)
            .await?
            .items
            .len(),
        1
    );
    access::configure(
        &f.pool,
        f.run,
        0,
        &[PolicyRule {
            recipient: denied.clone(),
            source_name: "review_sources".into(),
            allowed: false,
        }],
    )
    .await?;
    let original_source = plan.items[0].criteria[0].sources[0].source.clone();
    sqlx::query("UPDATE workflow_output_versions SET sha256=(SELECT sha256 FROM workflow_output_versions WHERE name='proposal_current') WHERE name='review_sources'")
        .execute(&f.pool).await?;
    let error = accepted_list::list(&f.pool, &allowed, &request)
        .await
        .expect_err("authorized source corruption");
    assert!(
        matches!(
            error.downcast_ref::<StorageError>(),
            Some(StorageError::Integrity)
        ),
        "{error:?}"
    );
    assert!(accepted_list::list(&f.pool, &denied, &request)
        .await?
        .items
        .is_empty());
    sqlx::query("UPDATE workflow_output_versions SET sha256=$1 WHERE name='review_sources'")
        .bind(original_source.source_sha256)
        .execute(&f.pool)
        .await?;
    sqlx::query("UPDATE review_item_revisions SET payload_json='{}'")
        .execute(&f.pool)
        .await?;
    let error = accepted_list::list(&f.pool, &allowed, &request)
        .await
        .expect_err("wrong canonical digest");
    assert!(
        matches!(
            error.downcast_ref::<StorageError>(),
            Some(StorageError::Integrity)
        ),
        "{error:?}"
    );
    assert!(accepted_list::list(&f.pool, &denied, &request)
        .await?
        .items
        .is_empty());
    sqlx::query("DELETE FROM review_item_revisions")
        .execute(&f.pool)
        .await?;
    let error = accepted_list::list(&f.pool, &allowed, &request)
        .await
        .expect_err("missing canonical target");
    assert!(
        matches!(
            error.downcast_ref::<StorageError>(),
            Some(StorageError::Missing)
        ),
        "{error:?}"
    );
    assert!(accepted_list::list(&f.pool, &denied, &request)
        .await?
        .items
        .is_empty());
    Ok(())
}

#[tokio::test]
async fn normalized_list_cas_failure_rolls_back_cursor_and_competing_workers_hold_missing_target(
) -> Result<()> {
    use reviews::accepted_list_normalization::step;
    let dir = tempfile::tempdir()?;
    let url = format!(
        "{}",
        dir.path().join("list.sqlite").display()
    );
    let f = Fixture::seed(&url).await?;
    let proposal = f.publish("proposal_current", "proposal", None).await?;
    let a = f.plan("membership", proposal.clone()).await?;
    let mut b = f.plan("membership", proposal).await?;
    b.source_review_pass_id = "source-R2".into();
    b.items[0].source_review_pass_id = b.source_review_pass_id.clone();
    b.assignments.clear();
    f.scope(&a).await?;
    f.scope(&b).await?;
    sqlx::query("UPDATE review_storage_accepted_items AS a SET legacy_item_json=(SELECT r.payload_json FROM review_item_revisions r WHERE r.run_id=a.run_id AND r.source_review_pass_id=a.source_review_pass_id AND r.item_id=a.item_id AND r.item_revision=a.item_revision),revision_sha256=NULL").execute(&f.pool).await?;
    sqlx::query("DELETE FROM review_item_revisions WHERE source_review_pass_id='source-R2'")
        .execute(&f.pool)
        .await?;
    let conflict=crate::pg_fixture::WriteProbe::install(&f.pool,"publication_guards","UPDATE",
       "NEW.relation='control_review_storage_accepted_items' AND NEW.facts->>'revision_sha256' IS NOT NULL","RETURN NULL").await?;
    let failure=step(&f.pool,1).await.unwrap_err();
    assert!(format!("{failure:#}").contains("execution_record_changed control_review_storage_accepted_items"),"{failure:#}");
    assert_eq!(sqlx::query_scalar::<_,i64>("SELECT count(*) FROM review_storage_accepted_items WHERE status='unverified' AND legacy_item_json<>''").fetch_one(&f.pool).await?,2);
    conflict.remove().await?;
    let (left, right) = tokio::try_join!(step(&f.pool, 4), step(&f.pool, 4))?;
    assert!(left.complete && right.complete);
    assert_eq!(
        (
            left.examined + right.examined,
            left.normalized + right.normalized,
            left.held + right.held
        ),
        (2, 1, 1)
    );
    let held:(String,String)=sqlx::query_as("SELECT legacy_item_json,normalization_error FROM review_storage_accepted_items WHERE source_review_pass_id='source-R2'").fetch_one(&f.pool).await?;
    assert_eq!(
        held,
        (
            serde_json::to_string(&b.items[0])?,
            "missing_revision".into()
        )
    );
    Ok(())
}

#[tokio::test]
async fn normalized_list_rejects_non_utf8_and_retains_malformed_body_and_unrecognized_revision_fields() -> Result<()> {
    let f = Fixture::seed("").await?;
    let bad = sqlx::query("SELECT convert_from(decode('80ff','hex'),'UTF8')")
        .execute(&f.pool).await.unwrap_err();
    assert_eq!(bad.as_database_error().and_then(|e| e.code()).as_deref(), Some("22021"));
    let proposal = f.publish("proposal_current", "proposal", None).await?;
    let a = f.plan("membership-a", proposal).await?;
    let mut b = a.clone();
    b.review_pass_id = "membership-b".into();
    f.scope(&a).await?;
    f.scope(&b).await?;
    sqlx::query("UPDATE review_item_revisions SET payload_json=(payload_json::jsonb||jsonb_build_object('unknown','legacy field'))::text")
        .execute(&f.pool).await?;
    sqlx::query("UPDATE review_storage_accepted_items SET revision_sha256=NULL,legacy_item_json=CASE WHEN review_pass_id='membership-a' THEN chr(128)||chr(255) ELSE (SELECT payload_json FROM review_item_revisions LIMIT 1) END")
        .execute(&f.pool).await?;
    let progress = reviews::accepted_list_normalization::step(&f.pool,3).await?;
    assert_eq!((progress.examined,progress.held,progress.complete),(2,2,true));
    let reason: Vec<(String,String)> = sqlx::query_as(
        "SELECT review_pass_id,normalization_error FROM review_storage_accepted_items WHERE legacy_item_json<>'' ORDER BY review_pass_id"
    ).fetch_all(&f.pool).await?;
    assert_eq!(reason,vec![("membership-a".into(),"revision_bytes".into()),("membership-b".into(),"membership_item".into())]);
    assert_eq!(sqlx::query_scalar::<_,String>("SELECT encode(convert_to(legacy_item_json,'UTF8'),'hex') FROM review_storage_accepted_items WHERE review_pass_id='membership-a'").fetch_one(&f.pool).await?,"c280c3bf");
    Ok(())
}

async fn two_members_with_open_decisions(f: &Fixture) -> Result<ReviewerScopePlan> {
    let proposal = f.publish("proposal_current", "proposal", None).await?;
    let mut plan = f.plan("membership", proposal).await?;
    let mut sibling = plan.items[0].clone();
    sibling.item_id = "sibling".into();
    for mut assignment in plan.assignments.clone() {
        assignment.item_id = sibling.item_id.clone();
        plan.assignments.push(assignment);
    }
    plan.items.push(sibling);
    f.scope(&plan).await?;
    for id in ["merged", "sibling"] {
        let mut decision = f.decision(&plan, 0, id, None, &[("c0", CriterionStatus::Open)]);
        decision.item_id = id.into();
        f.deliver(&decision).await?;
    }
    Ok(plan)
}

async fn restore_legacy_memberships(pool: &PgPool) -> Result<()> {
    sqlx::query("UPDATE review_storage_accepted_items AS a SET revision_sha256=NULL,
        legacy_item_json=(SELECT r.payload_json FROM review_item_revisions r WHERE r.run_id=a.run_id
        AND r.source_review_pass_id=a.source_review_pass_id AND r.item_id=a.item_id AND r.item_revision=a.item_revision)")
        .execute(pool).await?;
    Ok(())
}

#[tokio::test]
async fn normalized_list_damaged_publication_retains_original_and_restart_reaches_later_row(
) -> Result<()> {
    let dir = tempfile::tempdir()?;
    let url = format!(
        "{}",
        dir.path().join("list.sqlite").display()
    );
    let f = Fixture::seed(&url).await?;
    two_members_with_open_decisions(&f).await?;
    restore_legacy_memberships(&f.pool).await?;
    let before: (String,String,String) = sqlx::query_as("SELECT legacy_item_json,status,sources_json FROM review_storage_accepted_items WHERE item_id='merged'").fetch_one(&f.pool).await?;
    sqlx::query("UPDATE review_item_decisions SET publication_json=chr(128)||chr(255) WHERE item_id='merged'").execute(&f.pool).await?;
    let first = reviews::accepted_list_normalization::step(&f.pool, 1).await?;
    assert_eq!(
        (first.examined, first.normalized, first.held, first.complete),
        (1, 0, 1, false)
    );
    f.pool.close().await;

    let reopened = crate::pg_fixture::registered(&url).await?;
    let rest = reviews::accepted_list_normalization::step(&reopened, 4).await?;
    assert_eq!(
        (rest.examined, rest.normalized, rest.held, rest.complete),
        (1, 1, 0, true)
    );
    let after: (String,String,String) = sqlx::query_as("SELECT legacy_item_json,status,sources_json FROM review_storage_accepted_items WHERE item_id='merged' AND normalization_error='membership_provenance' AND revision_sha256 IS NULL").fetch_one(&reopened).await?;
    assert_eq!(before, after);
    assert_eq!(
        sqlx::query_scalar::<_, String>(
            "SELECT encode(convert_to(publication_json,'UTF8'),'hex') FROM review_item_decisions WHERE item_id='merged'"
        )
        .fetch_one(&reopened)
        .await?,
        "c280c3bf"
    );
    Ok(())
}

#[tokio::test]
async fn normalized_list_damaged_sibling_keeps_exact_healthy_pages_for_pass_and_aggregate(
) -> Result<()> {
    use db::{
        repos::review_source_access::Recipient,
        review_storage::accepted_list::{self, ListRequest},
    };
    let f = Fixture::seed("").await?;
    let plan = two_members_with_open_decisions(&f).await?;
    let mut aggregate = plan.clone();
    aggregate.review_pass_id = "accepted:membership".into();
    aggregate.assignments.clear();
    f.scope(&aggregate).await?;
    // A later CAS replacement in the now-historical pass must not replace the
    // earlier decision's source or status in its already-accepted aggregate.
    let replacement = f.decision(
        &plan,
        0,
        "later",
        Some("merged"),
        &[("c0", CriterionStatus::Verified)],
    );
    let (_, late_source) = f.deliver(&replacement).await?;
    let reader = Recipient::Principal {
        run_id: f.run,
        principal_id: "reader".into(),
    };
    let mut originals = Vec::new();
    for pass in [&plan.review_pass_id, &aggregate.review_pass_id] {
        let req = ListRequest {
            limit: 1,
            review_pass_id: Some(pass.clone()),
            ..Default::default()
        };
        let page = accepted_list::list(&f.pool, &reader, &req).await?;
        assert_eq!(page.items[0].item.item_id, "merged");
        assert_eq!(
            page.items[0].sources.contains(&late_source),
            pass == &plan.review_pass_id
        );
        originals.push((req, serde_json::to_value(&page.items[0])?));
    }
    restore_legacy_memberships(&f.pool).await?;
    sqlx::query("UPDATE review_item_decisions SET payload_json='{' WHERE item_id='sibling'")
        .execute(&f.pool)
        .await?;
    for phase in ["rolling", "complete"] {
        if phase == "complete" {
            let progress = reviews::accepted_list_normalization::step(&f.pool, 8).await?;
            assert_eq!(
                (
                    progress.examined,
                    progress.normalized,
                    progress.held,
                    progress.complete
                ),
                (4, 2, 2, true)
            );
        }
        for (req, original) in &originals {
            let page = accepted_list::list(&f.pool, &reader, req).await?;
            assert_eq!(
                serde_json::to_value(&page.items)?,
                json!([original]),
                "{phase} {:?}",
                req.review_pass_id
            );
            assert!(page.next_after.is_none());
        }
    }
    Ok(())
}

#[tokio::test]
async fn normalized_list_damaged_aggregate_receipt_and_missing_decision_identity_hold_exact_rows(
) -> Result<()> {
    let f = Fixture::seed("").await?;
    let plan = two_members_with_open_decisions(&f).await?;
    let mut aggregate = plan.clone();
    aggregate.review_pass_id = "accepted:membership".into();
    aggregate.assignments.clear();
    f.scope(&aggregate).await?;
    restore_legacy_memberships(&f.pool).await?;
    sqlx::query("UPDATE review_item_decisions SET receipt_json='{' WHERE item_id='sibling'")
        .execute(&f.pool)
        .await?;
    sqlx::query("UPDATE review_item_decisions SET payload_json=(payload_json::jsonb||jsonb_build_object('decision_id','missing'))::text WHERE item_id='merged'")
        .execute(&f.pool).await?;
    let progress = reviews::accepted_list_normalization::step(&f.pool, 8).await?;
    assert_eq!(
        (
            progress.examined,
            progress.normalized,
            progress.held,
            progress.complete
        ),
        (4, 1, 3, true)
    );
    let healthy: (String,String) = sqlx::query_as("SELECT review_pass_id,item_id FROM review_storage_accepted_items WHERE normalization_error IS NULL AND revision_sha256 IS NOT NULL")
        .fetch_one(&f.pool).await?;
    assert_eq!(healthy, ("membership".into(), "sibling".into()));
    assert_eq!(sqlx::query_scalar::<_,i64>("SELECT count(*) FROM review_storage_accepted_items WHERE normalization_error='membership_provenance' AND legacy_item_json<>''")
        .fetch_one(&f.pool).await?,3);
    Ok(())
}

#[cfg(test)]
mod pg_fixture {
    include!(concat!(env!("CARGO_MANIFEST_DIR"), "/../db/src/test_postgres.rs"));
}
