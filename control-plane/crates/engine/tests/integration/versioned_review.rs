/// The review stage of the shipped workflow with four routed reviewers and no
/// place for intermediate files.
struct VersionedReview {
    pool: sqlx::PgPool,
    run_id: RunId,
    orchestrator: Orchestrator,
    /// The attempt that routed the reviewers, and the generation of its selection.
    origin: StageExecutionId,
    selection: i64,
    plan: domain::routing::AgentSelectionPlanV1,
    _temp: tempfile::TempDir,
}

enum Review {
    Accepted,
    /// The supplier finished, but nothing was accepted.
    Unpublished,
    Failed,
}

impl VersionedReview {
    async fn routed() -> Self {
        use db::repos::workflow_outputs::{self, CommitOutputs};
        use std::collections::BTreeMap;

        let pool = test_pool().await;
        let temp = tempfile::tempdir().unwrap();
        let workflow_path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../../examples/workflows/full-mvp-live.yaml");
        let idea_id = IdeaId::new();
        ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
        let run_id = RunId::new();
        let mut run = make_run(run_id, idea_id, RunStatus::Running);
        run.workspace_root = temp.path().to_str().unwrap().into();
        run.review_routing_json = Some(
            serde_json::to_string(&domain::routing::ReviewRoutingOptions {
                mode: domain::routing::ReviewRoutingMode::Dynamic,
                force_include: [
                    "proposal_reviewer_product_owner",
                    "proposal_reviewer_architect",
                    "proposal_reviewer_ui",
                    "proposal_reviewer_ux",
                ]
                .map(str::to_owned)
                .into(),
                override_reason: Some(
                    "Exercise the same four native review producers on both attempts".into(),
                ),
                ..Default::default()
            })
            .unwrap(),
        );
        run.current_state = Some("state_4_proposal_reviewed".into());
        run.workflow_yaml_path = Some(workflow_path.to_str().unwrap().into());
        run.agent_catalog_yaml_path = Some(test_agent_catalog_yaml_path());
        run.artifact_root = temp.path().join("no-directory").to_str().unwrap().into();
        std::fs::write(&run.artifact_root, "cannot hold intermediate files").unwrap();
        complete_fixture_snapshot_quartet(&mut run);
        runs::insert(&pool, &run).await.unwrap();
        let mut stage = make_stage(StageExecutionId::new(), run_id, StageStatus::Pending);
        stage.stage_id = run.current_state.unwrap();
        let mut previous = stage.clone();
        previous.id = StageExecutionId::new();
        previous.started_at -= chrono::Duration::minutes(10);
        stage.attempt_number = 2;
        stages::insert(&pool, &previous).await.unwrap();
        stages::insert(&pool, &stage).await.unwrap();
        let proposal = "Review the proposal.";
        workflow_outputs::commit(
            &pool,
            &CommitOutputs {
                run_id,
                stage_execution_id: &previous.id.to_string(),
                agent_execution_id: None,
                expected_generation: 0,
                idempotency_key: "fixture:proposal",
                inputs: &[],
                outputs: &BTreeMap::from([
                    ("proposal_current".into(), proposal.into()),
                    ("idea_brief".into(), "Review routing".into()),
                    (
                        "proposal_review_product_owner".into(),
                        "review from the previous attempt".into(),
                    ),
                ]),
            },
        )
        .await
        .unwrap();
        stages::settle(
            &pool,
            previous.id,
            StageSettlementKind::Completed,
            Utc::now(),
        )
        .await
        .unwrap();
        let orchestrator = Orchestrator::new(
            pool.clone(),
            event_bus::new_bus(64),
            WorkQueue::new(pool.clone()),
        );
        orchestrator.advance_run(run_id).await.unwrap();
        let selection = workflow_outputs::current_generation(&pool, run_id)
            .await
            .unwrap();
        let record = workflow_outputs::read_at(&pool, run_id, "agent_selection_plan_v1", selection)
            .await
            .unwrap()
            .unwrap();
        let plan: domain::routing::AgentSelectionPlanV1 =
            serde_json::from_str(&record.content).unwrap();
        assert_eq!(
            plan.proposal_md5,
            format!("{:x}", md5::Md5::digest(proposal.as_bytes()))
        );
        assert_eq!(plan.selected_agents.len(), 4);
        Self {
            pool,
            run_id,
            orchestrator,
            origin: stage.id,
            selection,
            plan,
            _temp: temp,
        }
    }

    async fn advance(&self) {
        self.orchestrator.advance_run(self.run_id).await.unwrap();
    }

    async fn pending(&self) -> Vec<(String, serde_json::Value)> {
        work_items::list_by_run(&self.pool, self.run_id)
            .await
            .unwrap()
            .into_iter()
            .filter(|item| {
                item.kind == WorkItemKind::InvokeAgent && item.status == WorkItemStatus::Pending
            })
            .map(|item| (item.id, serde_json::from_str(&item.payload_json).unwrap()))
            .collect()
    }

    /// Claim one queued reviewer and settle it the way the executor does.
    async fn settle(
        &self,
        (item, payload): &(String, serde_json::Value),
        review: Review,
    ) -> String {
        use db::repos::workflow_outputs::{self, CommitOutputs};

        let stage = payload["stage_execution_id"].as_str().unwrap();
        let name = payload["task_outputs"][0].as_str().unwrap().to_owned();
        let mut agent = make_agent_execution(stage.parse().unwrap(), AgentStatus::Running);
        agent.agent_id = payload["agent_id"].as_str().unwrap().into();
        agent.provider = payload["provider"].as_str().unwrap().into();
        agent_executions::insert(&self.pool, &agent).await.unwrap();
        let execution = agent.id.to_string();
        let mut claimed = payload.clone();
        claimed["p058_claimed"]["agent_execution_id"] = serde_json::json!(&execution);
        claimed["workflow_output_execution"] = serde_json::json!(&execution);
        claimed["workflow_output_generation"] = payload["p060_input_generation"].clone();
        claimed["workflow_data_plane"] = serde_json::json!("forge_api_v1");
        sqlx::query("UPDATE work_items SET status='running', attempt_count=1, payload_json=$1 WHERE id=$2 AND status='pending'")
            .bind(claimed.to_string()).bind(item).execute(&self.pool).await.unwrap();
        sqlx::query("INSERT INTO artifact_source_generation_claims
            (run_id,owner_id,stage_execution_id,agent_execution_id,source_work_item_id,created_at,updated_at)
            VALUES ($1,$2,$2,$3,$4,$5,$5)")
            .bind(self.run_id.to_string()).bind(stage).bind(&execution).bind(item)
            .bind(Utc::now().to_rfc3339()).execute(&self.pool).await.unwrap();
        if matches!(review, Review::Accepted) {
            workflow_outputs::commit(
                &self.pool,
                &CommitOutputs {
                    run_id: self.run_id,
                    stage_execution_id: stage,
                    agent_execution_id: Some(&execution),
                    expected_generation: self.selection,
                    idempotency_key: &execution,
                    inputs: &["proposal_current".into()],
                    outputs: &std::collections::BTreeMap::from([(
                        name.clone(),
                        format!("result of {}", agent.agent_id),
                    )]),
                },
            )
            .await
            .unwrap();
        }
        let failed = matches!(review, Review::Failed);
        sqlx::query("UPDATE agent_executions SET status=$2 WHERE id=$1")
            .bind(&execution)
            .bind(if failed { "failed" } else { "completed" })
            .execute(&self.pool)
            .await
            .unwrap();
        let mut facts = AgentExecutionRuntimeFacts::defaults_for(agent.id, Utc::now());
        facts.valid_required_outputs = !failed;
        facts.output_settlement = if failed {
            AgentOutputSettlement::MissingRequiredOutputs
        } else {
            AgentOutputSettlement::ValidOutputsFromCompletedExecution
        };
        facts.failure_kind = failed.then_some(AgentFailureKind::MissingRequiredOutputs);
        agent_execution_runtime_facts::upsert(&self.pool, &facts)
            .await
            .unwrap();
        if failed {
            work_items::fail(&self.pool, item, "missing required outputs")
                .await
                .unwrap();
        } else {
            work_items::complete(&self.pool, item).await.unwrap();
        }
        name
    }

    async fn stage(&self, id: &str) -> StageExecution {
        stages::find_by_id(&self.pool, id.parse().unwrap())
            .await
            .unwrap()
            .unwrap()
    }

    /// The aggregator's payload and the accepted corpus that it is pinned to.
    async fn aggregation(&self) -> (serde_json::Value, serde_json::Value) {
        let pending = self.pending().await;
        assert_eq!(pending.len(), 1);
        let aggregate = pending[0].1.clone();
        assert_eq!(aggregate["task_name"], "aggregate_proposal_reviews");
        let bundle = db::repos::workflow_outputs::read_at(
            &self.pool,
            self.run_id,
            "review_corpus_bundle_v2",
            aggregate["p060_input_generation"].as_i64().unwrap(),
        )
        .await
        .unwrap()
        .unwrap();
        (aggregate, serde_json::from_str(&bundle.content).unwrap())
    }

    /// Every selected review is an accepted version of the expected attempt.
    async fn assert_corpus(
        &self,
        manifest: serde_json::Value,
        attempt_of: impl Fn(&str) -> String,
    ) {
        let versions = manifest["selected_review_versions"].as_array().unwrap();
        assert_eq!(versions.len(), self.plan.selected_agents.len());
        for version in versions {
            let name = version["name"].as_str().unwrap();
            let record = db::repos::workflow_outputs::read_at(
                &self.pool,
                self.run_id,
                name,
                version["generation"].as_i64().unwrap(),
            )
            .await
            .unwrap()
            .unwrap();
            assert_eq!(record.sha256, version["sha256"]);
            assert_eq!(record.stage_execution_id, attempt_of(name), "{name}");
            assert_eq!(version["stage_execution_id"], record.stage_execution_id);
        }
        let bundle: domain::routing::ReviewCorpusBundleV2 =
            serde_json::from_value(manifest).unwrap();
        assert_eq!(bundle.selection_plan_hash, self.plan.plan_hash);
        assert_eq!(bundle.reviewer_count, 4);
    }
}

#[tokio::test]
async fn p117_dynamic_review_routes_and_aggregates_without_artifact_files() {
    let review = VersionedReview::routed().await;
    let mut names = Vec::new();
    for item in review.pending().await {
        names.push(review.settle(&item, Review::Accepted).await);
    }
    assert_eq!(names.len(), 4);
    review.advance().await;
    let (aggregate, manifest) = review.aggregation().await;
    let inputs = aggregate["task_inputs"].as_array().unwrap();
    assert!(names
        .iter()
        .all(|name| inputs.contains(&serde_json::json!(name))));
    assert!(names
        .iter()
        .all(|name| aggregate["prompt"].as_str().unwrap().contains(name)));
    review
        .assert_corpus(manifest, |_| review.origin.to_string())
        .await;
}

#[tokio::test]
async fn p117_dynamic_review_rejects_an_earlier_attempts_output() {
    let review = VersionedReview::routed().await;
    for item in review.pending().await {
        let unpublished = item.1["task_outputs"][0] == "proposal_review_product_owner";
        review
            .settle(
                &item,
                if unpublished {
                    Review::Unpublished
                } else {
                    Review::Accepted
                },
            )
            .await;
    }
    review.advance().await;
    assert!(review.pending().await.is_empty());
    let blocked = review.stage(&review.origin.to_string()).await;
    assert_eq!(blocked.status, StageStatus::Blocked);
    assert!(blocked
        .validation_failure_json
        .unwrap()
        .contains("another stage attempt"));
}

/// A handoff runs one reviewer in a new stage attempt. The reviews that the
/// first attempt accepted stay valid, and no failed reviewer is forgotten.
async fn check_reviewer_handoff(failing: &[&str]) {
    let review = VersionedReview::routed().await;
    for item in review.pending().await {
        let failed = failing.contains(&item.1["task_outputs"][0].as_str().unwrap());
        review
            .settle(
                &item,
                if failed {
                    Review::Failed
                } else {
                    Review::Accepted
                },
            )
            .await;
    }
    let mut attempts = std::collections::BTreeMap::new();
    for done in 0..failing.len() {
        review.advance().await;
        let pending = review.pending().await;
        assert_eq!(pending.len(), 1, "handoff after {done} others");
        let payload = &pending[0].1;
        assert_eq!(
            payload["targeted_retry"]["reason"],
            "auto_contract_output_retry"
        );
        assert_eq!(payload["p060_input_generation"], review.selection);
        let name = review.settle(&pending[0], Review::Accepted).await;
        let attempt = payload["stage_execution_id"].as_str().unwrap().to_owned();
        assert!(
            attempts.insert(name, attempt).is_none(),
            "a reviewer was handed off twice"
        );
    }
    review.advance().await;
    let (aggregate, manifest) = review.aggregation().await;
    let current = aggregate["stage_execution_id"].as_str().unwrap();
    assert_eq!(review.stage(current).await.status, StageStatus::Running);
    assert_eq!(
        review.stage(&review.origin.to_string()).await.status,
        StageStatus::Skipped
    );
    review
        .assert_corpus(manifest, |name| {
            attempts
                .get(name)
                .cloned()
                .unwrap_or_else(|| review.origin.to_string())
        })
        .await;
}

#[tokio::test]
async fn p117_dynamic_review_keeps_the_accepted_reviews_after_a_handoff() {
    check_reviewer_handoff(&["proposal_review_product_owner"]).await;
}

#[tokio::test]
async fn p117_dynamic_review_hands_off_every_failed_reviewer() {
    check_reviewer_handoff(&["proposal_review_product_owner", "proposal_review_architect"]).await;
}
