//! The frozen P070-R4 archive omits four reviewer advisories from its nine
//! author obligations. Keep that legacy case separate. In this explicit new
//! review fixture a selected reviewer adopts only those nine obligations. Each
//! adoption cites the original reviewer bytes, digest, and exact JSON pointer.
//! New reviewer execution IDs and decisions belong exclusively to this run.
use super::*;
use std::collections::{BTreeMap, BTreeSet};

const DEFERRED: &str = "P070-OBSROLL-R4-003";

struct ArchiveReview {
    case: Value,
    backlog: Value,
    responses: Value,
    accepted_rounds: Mutex<usize>,
    decide: bool,
}

impl ArchiveReview {
    fn new(decide: bool) -> Result<Self> {
        let archive: Value =
            serde_json::from_str(include_str!("../fixtures/review-context-archives.json"))?;
        let case = archive["cases"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["case_id"] == "p070-r4")
            .unwrap()
            .clone();
        let backlog = serde_json::from_str(
            case["inputs"]["score_lift_backlog"]["content"]
                .as_str()
                .unwrap(),
        )?;
        let responses: Value = serde_json::from_str(include_str!(
            "../fixtures/review-context-archive-responses.json"
        ))?;
        let expected_archives = [
            (
                "forge-refinement-replay-2026-12-07.zip",
                "fac5b37b736a9c18b0e482d31ed4af7d6854a0949b0d928391d0c471fc5f5822",
            ),
            (
                "forge-acceptance-replay.zip",
                "304687fca5a750fe8e3359836c7411975f8840f85d02f1bb6ff49ec72e3be47a",
            ),
        ];
        assert!(expected_archives
            .iter()
            .any(|(file, sha256)| responses["archive"] == *file
                && responses["archive_sha256"] == *sha256));
        assert_eq!(case["review_pass_id"], "f0050972-3c01-4fe8-b243-5b11a03f429a");
        for (member, expected_sha256) in [
            (
                "proposal_current",
                "06502abadf48eaf703c4e3c8e1fa5e5218a60d8b88b038a5b6d304ac288996cd",
            ),
            (
                "revision_summary",
                "1b8dbc101f3fa1ec773fb1fb8110d36262193b6014317b704eaf13a5ec09b4b1",
            ),
            (
                "coverage",
                "1243784c61f3e98bef375453b5eb78a013babc9b3f9a8de491dffeef0e5fc872",
            ),
        ] {
            assert_eq!(
                responses["cases"]["p070-r4"][member]["sha256"],
                expected_sha256
            );
        }
        let responses = responses["cases"]["p070-r4"].clone();
        for r in responses.as_object().unwrap().values() {
            assert_eq!(
                db::evidence_spool::sha256_hex(r["content"].as_str().unwrap().as_bytes()),
                r["sha256"]
            );
        }
        Ok(Self {
            case,
            backlog,
            responses,
            accepted_rounds: Default::default(),
            decide,
        })
    }

    fn adopted_issues(&self) -> Result<Value> {
        let mut adopted = Vec::new();
        for obligation in self.backlog["items"].as_array().unwrap() {
            let mut origins = Vec::new();
            for record in self.case["selected_reviews"].as_array().unwrap() {
                let bytes = record["content"].as_str().unwrap();
                assert_eq!(
                    db::evidence_spool::sha256_hex(bytes.as_bytes()),
                    record["sha256"]
                );
                let old: Value = serde_json::from_str(bytes)?;
                for (i, issue) in old["issues"].as_array().unwrap().iter().enumerate() {
                    if issue["id"] == obligation["id"] {
                        let pointer = format!("/issues/{i}");
                        origins.push(json!({"id":obligation["id"], "original_issue":issue,
                            "archived_source":{"historical_run_id":self.case["historical_run_id"],"review_pass_id":self.case["review_pass_id"],
                            "name":record["name"],"sha256":record["sha256"],"pointer":pointer}}));
                    }
                }
            }
            anyhow::ensure!(
                origins.len() == 1,
                "ambiguous or absent archived issue {}",
                obligation["id"]
            );
            adopted.push(origins.pop().unwrap());
        }
        Ok(json!(adopted))
    }

    fn reviewer(&self, req: &ExecutionRequest, round: usize) -> Result<Value> {
        let mut review = json!({"agent_id":req.agent_id,"role":"reviewer","score":10.0,"decision":"approved","verdict":"approved",
            "summary":"No new issue","issues":[],"blocking_issues":[],"non_blocking_issues":[],"suggestions":[],"assumptions":[]});
        let assignment: Value = serde_json::from_str(
            req.prompt
                .lines()
                .find_map(|line| line.strip_prefix("P113 independent review assignment: "))
                .context("missing assignment for selected reviewer")?,
        )?;
        if round == 0 {
            if assignment["selected_agent_ids"][0] == req.agent_id {
                review["issues"] = self.adopted_issues()?;
                review["score"] = json!(8.0);
                review["verdict"] = json!("changes_required");
                review["decision"] = json!("changes_required");
            }
        } else {
            let items = assignment["items"]
                .as_array()
                .context("missing assignment items")?;
            anyhow::ensure!(items.len() == 9);
            let item = items
                .iter()
                .find(|item| item["item_id"] == DEFERRED)
                .unwrap();
            assert_eq!(item["required_criterion_ids"], json!([DEFERRED]));
            if self.decide && assignment["selected_agent_ids"][0] == req.agent_id {
                let proposal = &assignment["reviewed_proposal"];
                review["review_item_decisions"] = json!([{"schema_version":1,"run_id":req.run_id,"source_review_pass_id":item["source_review_pass_id"],
                    "item_id":DEFERRED,"item_revision":item["item_revision"],"reviewed_proposal":proposal,
                    "issuer":{"type":"reviewer","agent_execution_id":req.agent_execution_id},"review_pass_id":req.stage_execution_id,
                    "decision_id":format!("{}:deferred-item",req.agent_execution_id.unwrap()),"expected_previous_decision_id":null,
                    "criterion_results":[{"criterion_id":DEFERRED,"status":"open","basis":"The pinned draft still records the external prerequisite hold",
                    "evidence":[{"source":proposal,"selector":{"type":"json_pointer","pointer":"/status"}}]}]}]);
            }
        }
        Ok(review)
    }
}

#[async_trait]
impl acp::adapters::AcpAdapter for ArchiveReview {
    fn provider_name(&self) -> &str {
        "claude"
    }

    async fn execute(&self, req: ExecutionRequest) -> Result<ExecutionResult> {
        let task = req
            .prompt
            .lines()
            .find_map(|line| line.strip_prefix("## Task: "))
            .context("missing dispatched task")?;
        let inputs = req
            .input_manifest
            .as_ref()
            .and_then(|m| m.workflow_records())
            .unwrap_or_default();
        let input = |name| {
            inputs
                .iter()
                .find(|r| r.name == name)
                .context("missing actual input")
        };
        let archive_input = |name: &str| {
            self.case["inputs"][name]["content"]
                .as_str()
                .unwrap()
                .to_string()
        };
        let mut outputs = BTreeMap::<String, String>::new();
        let round = *self.accepted_rounds.lock().unwrap();
        match task {
            "normalize_idea_and_open_run" => {
                outputs.insert(
                    "idea_brief".into(),
                    json!({"goal":"P070 archived review obligations"}).to_string(),
                );
                outputs.insert(
                    "orchestrator_summary".into(),
                    json!({"summary":"P070 R4 replay"}).to_string(),
                );
                outputs.insert("run_state".into(), archive_input("run_state"));
            }
            "draft_initial_proposal" => {
                outputs.insert("proposal_current".into(), archive_input("proposal_current"));
                outputs.insert(
                    "proposal_revision_summary".into(),
                    json!({"summary":"P070 R4 immutable original"}).to_string(),
                );
            }
            t if t.starts_with("dynamic_review_") => {
                let name = format!(
                    "proposal_review_{}",
                    req.agent_id
                        .strip_prefix("proposal_reviewer_")
                        .unwrap_or(&req.agent_id)
                );
                outputs.insert(name, self.reviewer(&req, round)?.to_string());
            }
            "aggregate_proposal_reviews" => {
                let corpus = input("review_corpus_bundle_v2")?;
                let manifest: Value = serde_json::from_str(&corpus.content)?;
                let reference = json!({"run_id":req.run_id,"review_pass_id":manifest["review_pass_id"],"stage_execution_id":manifest["stage_execution_id"],
                    "attempt_number":manifest["attempt_number"],"producing_generation":corpus.generation,"source_sha256":corpus.sha256});
                let mut summary: Value =
                    serde_json::from_str(&archive_input("proposal_review_summary"))?;
                let mut backlog = self.backlog.clone();
                for record in [&mut summary, &mut backlog] {
                    record["review_pass_id"] = manifest["review_pass_id"].clone();
                    record["review_corpus_ref"] = reference.clone();
                }
                if round == 0 {
                    let source_ids: BTreeSet<_> = manifest["source_issues"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .map(|x| x["issue_id"].as_str().unwrap())
                        .collect();
                    assert_eq!(source_ids.len(), 9);
                    for item in backlog["items"].as_array_mut().unwrap() {
                        assert!(source_ids.contains(item["id"].as_str().unwrap()));
                        item["source_issue_ids"] = json!([item["id"]]);
                        // This aggregator adopts the nine archived obligations and their recorded actions.
                        item["required"] = json!(true);
                        item["status_basis"] = item["action"].clone();
                        if item["status"] == "external_hold" {
                            item["resume_when"] = item["action"].clone();
                        }
                    }
                } else {
                    assert!(manifest["source_issues"].as_array().unwrap().is_empty());
                    backlog["items"] = json!([]);
                    for (field, val) in [
                        ("pass", json!(true)),
                        ("average_score", json!(10.0)),
                        ("aggregate_score", json!(10.0)),
                        ("min_individual_score", json!(10.0)),
                        ("blocker_count", json!(0)),
                        ("decision", json!("approved")),
                        ("blocking_issues", json!([])),
                        ("blocking_required_changes", json!([])),
                        ("advisory_follow_ups", json!([])),
                        (
                            "summary",
                            json!("All selected reviewers approve; no new issue"),
                        ),
                    ] {
                        summary[field] = val;
                    }
                }
                outputs.insert("proposal_review_summary".into(), summary.to_string());
                outputs.insert("score_lift_backlog".into(), backlog.to_string());
                outputs.insert(
                    "reviewer_scope_plan".into(),
                    json!({"scope":"Selected reviewers"}).to_string(),
                );
                outputs.insert(
                    "proposal_fact_digest".into(),
                    archive_input("proposal_fact_digest"),
                );
                outputs.insert("run_state".into(), archive_input("run_state"));
                *self.accepted_rounds.lock().unwrap() += 1;
            }
            "refine_proposal" => {
                assert_eq!(inputs.len(), 7);
                let backlog: Value = serde_json::from_str(&input("score_lift_backlog")?.content)?;
                let waits = req
                    .input_manifest
                    .as_ref()
                    .and_then(acp::input_context::InputManifest::review_external_waits)
                    .context("P070 writer missing separate external wait list")?;
                assert_eq!(
                    waits["source"]["source_sha256"],
                    input("score_lift_backlog")?.sha256
                );
                assert_eq!(waits["items"].as_array().unwrap().len(), 1);
                let wait = &waits["items"][0];
                assert_eq!(wait["id"], DEFERRED);
                assert_eq!(wait["owner_class"], "external_prerequisite_owner");
                let pinned = backlog.pointer(wait["pointer"].as_str().unwrap()).unwrap();
                assert_eq!(pinned["id"], wait["id"]);
                assert_eq!(wait["resume_when"], pinned["action"]);
                for (now, original) in backlog["items"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .zip(self.backlog["items"].as_array().unwrap())
                {
                    for (field, value) in original.as_object().unwrap() {
                        assert_eq!(&now[field], value);
                    }
                }
                let addressed: Vec<_> = backlog["items"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|i| i["id"].as_str().unwrap())
                    .filter(|id| *id != DEFERRED)
                    .collect();
                assert_eq!(addressed.len(), 8);
                let archive_body = |name: &str| {
                    self.responses[name]["content"]
                        .as_str()
                        .unwrap()
                        .to_string()
                };
                let incomplete: Value = serde_json::from_str(&archive_body("incomplete_coverage"))?;
                assert_eq!(
                    engine::proposal_refinement::coverage_issues(&self.backlog, &incomplete),
                    [format!("coverage is missing backlog item ID {DEFERRED}")]
                );
                let mut coverage: Value = serde_json::from_str(&archive_body("coverage"))?;
                assert_eq!(
                    coverage["source_review_pass_id"],
                    self.case["review_pass_id"]
                );
                assert_eq!(coverage["backlog_items_deferred"], json!([DEFERRED]));
                assert_eq!(coverage["backlog_items_addressed"], json!(addressed));
                assert!(incomplete["backlog_items_deferred"]
                    .as_array()
                    .unwrap()
                    .is_empty());
                coverage["source_review_pass_id"] = backlog["review_pass_id"].clone();
                outputs.insert("proposal_current".into(), archive_body("proposal_current"));
                let mut summary: Value = serde_json::from_str(&archive_body("revision_summary"))?;
                summary["source_review_pass_id"] = backlog["review_pass_id"].clone();
                outputs.insert("proposal_revision_summary".into(), summary.to_string());
                outputs.insert("proposal_feedback_coverage".into(), coverage.to_string());
            }
            _ => anyhow::bail!("unexpected archive task {task}"),
        }
        let mut result = ExecutionResult::from_durable_submission(
            req.agent_execution_id.context("missing execution id")?,
        );
        result.session_generation_id = req.session_generation_id;
        result.discovered_artifacts = outputs
            .into_iter()
            .map(|(name, body)| acp::DiscoveredArtifact {
                name,
                content: body.into_bytes(),
                source_path: None,
                source_kind: acp::DiscoveredArtifactSourceKind::ProviderEnvelope,
            })
            .collect();
        Ok(result)
    }
}

async fn replay(transport: &str, decide: bool) -> Result<Value> {
    let FrozenRun {
        pool, run_id, _dir, ..
    } = frozen_run(transport, true).await?;
    // The original proposal declares these repository evidence files. Recreate
    // that part of its workspace so the ordinary readiness validator can run.
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
    for relative in [
        "docs/evidence/rollout-contract/operator-readback/p084-full-surface.fixture.json",
        "docs/evidence/rollout-contract/negative/missing-operator-decision-fields.json",
        "docs/evidence/rollout-contract/negative/missing-hold-and-rollback.json",
    ] {
        let target = _dir.path().join(relative);
        std::fs::create_dir_all(target.parent().unwrap())?;
        std::fs::copy(root.join(relative), target)?;
    }
    let events = engine::event_bus::new_bus(128);
    let queue = WorkQueue::new(pool.clone());
    let orchestrator = Arc::new(Orchestrator::new(
        pool.clone(),
        events.clone(),
        queue.clone(),
    ));
    let provider = Arc::new(ArchiveReview::new(decide)?);
    let runtime = Arc::new(acp::AcpRuntimeManager::new_with_adapters(vec![
        provider.clone()
    ]));
    let executor =
        BackgroundExecutor::new(pool.clone(), queue, orchestrator.clone(), runtime, events);
    let mut before_review = false;
    let mut idle_polls = 0;
    let drain = async {
        loop {
            let view = db::repos::review_context::readback(&pool, run_id).await?;
            if let Some(origin) = view.passes.iter().find(|p| p.answered_item_count == 9) {
                if origin.decisions.is_empty() {
                    assert_eq!(origin.verified_item_count, 0);
                    assert!(origin
                        .items
                        .iter()
                        .all(|i| i.status == domain::review_context::ReviewItemStatus::Unverified));
                    before_review = true;
                }
            }
            let run = runs::find_by_id(&pool, run_id).await?.unwrap();
            if run.status != RunStatus::Running {
                return anyhow::Ok(run.status);
            }
            if Box::pin(executor.process_next_item()).await? {
                continue;
            }

            // A claim can miss pending work until its scheduled time passes
            // the scheduler's whole-second cutoff. Advance only without pending work.
            idle_polls += 1;
            let due: Option<chrono::DateTime<chrono::Utc>> = sqlx::query_scalar(
                "SELECT scheduled_at FROM work_items WHERE run_id=$1 AND status='pending'
                 ORDER BY scheduled_at LIMIT 1",
            )
            .bind(run_id.to_string())
            .fetch_optional(&pool)
            .await?;
            let wait = if let Some(due) = due {
                (due - chrono::Utc::now()).to_std().unwrap_or_default()
            } else {
                orchestrator.advance_run(run_id).await?;
                std::time::Duration::ZERO
            };
            tokio::time::sleep(wait.max(std::time::Duration::from_millis(50))).await;
        }
    };
    let stopped_status =
        match tokio::time::timeout(std::time::Duration::from_secs(240), drain).await {
            Ok(result) => Some(result?),
            Err(_) => None,
        };
    if stopped_status != Some(RunStatus::Completed) {
        let run = runs::find_by_id(&pool, run_id).await?.unwrap();
        let stages: Vec<_> = stages::list_by_run(&pool, run_id)
            .await?
            .into_iter()
            .map(|s| (s.stage_id, s.status, s.attempt_number))
            .collect();
        let queue: Vec<_> = work_items::list_by_run(&pool, run_id)
            .await?
            .into_iter()
            .map(|w| {
                (
                    w.kind,
                    w.stage_id,
                    w.status,
                    w.scheduled_at,
                    w.attempt_count,
                    w.last_error,
                )
            })
            .collect();
        anyhow::bail!(
            "P070 {transport} decide={decide} run={run_id} timed_out={} status={:?} current={:?} idle_polls={idle_polls} now={} stages={stages:?} queue={queue:?}",
            stopped_status.is_none(), run.status, run.current_state, chrono::Utc::now()
        );
    }
    assert!(before_review);
    assert_eq!(*provider.accepted_rounds.lock().unwrap(), 2);
    let view = db::repos::review_context::readback(&pool, run_id).await?;
    let origin = view
        .passes
        .iter()
        .find(|p| p.answered_item_count == 9)
        .context("missing P070 origin")?;
    assert_eq!(origin.items.len(), 9);
    assert_eq!(origin.verified_item_count, 0);
    assert_eq!(origin.reopened_item_count, 0);
    for item in &origin.items {
        let expected = if decide && item.item_id == DEFERRED {
            domain::review_context::ReviewItemStatus::Open
        } else {
            domain::review_context::ReviewItemStatus::Unverified
        };
        assert_eq!(item.status, expected);
    }
    assert_eq!(origin.decisions.len(), usize::from(decide));
    for decision in &origin.decisions {
        assert_eq!(decision.decision.item_id, DEFERRED);
        assert_eq!(
            decision.decision.reviewed_proposal,
            origin.reviewed_proposal
        );
    }
    let frontier = workflow_outputs::current_generation(&pool, run_id).await?;
    let summary = workflow_outputs::read_at(&pool, run_id, "proposal_review_summary", frontier)
        .await?
        .context("accepted review summary missing")?;
    let summary: Value = serde_json::from_str(&summary.content)?;
    assert_eq!(summary["pass"], true);
    assert_eq!(summary["blocker_count"], 0);
    assert_eq!(summary["review_pass_id"], origin.review_pass_id);
    Ok(
        json!({"transport":transport,"historical_origin":provider.case["review_pass_id"],"replay_run_id":run_id,
        "source_review_pass_id":origin.source_review_pass_id,"accepted_next_review":origin.review_pass_id,"reviewed_proposal":origin.reviewed_proposal,
        "coverage_archive_member":provider.responses["coverage"]["member"],"coverage_archive_sha256":provider.responses["coverage"]["sha256"],
        "global_verdict":summary["decision"],"blocker_count":summary["blocker_count"],"answered":origin.answered_item_count,
        "verified":origin.verified_item_count,"reopened":origin.reopened_item_count,"items":origin.items,"independent_decisions":origin.decisions}),
    )
}

#[test]
fn review_context_p070_r4_accepted_next_review_in_both_transports() -> Result<()> {
    std::thread::Builder::new()
        .stack_size(16 * 1024 * 1024)
        .spawn(|| -> Result<()> {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()?;
            let mut cases = Vec::new();
            for transport in ["files", "versioned_api"] {
                for decide in [false, true] {
                    cases.push(runtime.block_on(replay(transport, decide))?);
                }
            }
            if let Some(archive_report) = std::env::var_os("CHAINWORKS_REVIEW_CONTEXT_ARCHIVE_REPORT") {
                let report = std::path::Path::new(&archive_report).with_file_name("p070-r4-next-review.json");
                if let Some(parent) = report.parent() { std::fs::create_dir_all(parent)?; }
                std::fs::write(report,serde_json::to_vec_pretty(&json!({"scenario":"explicit_v1_adoption_of_nine_original_obligations","cases":cases}))?)?;
            }
            Ok(())
        })?
        .join()
        .expect("archive replay thread panicked")
}
