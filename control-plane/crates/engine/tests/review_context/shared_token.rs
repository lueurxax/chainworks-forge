//! Some archived reviewers put multiple named findings in one JSON string.
use super::*;

const TEXT: &str =
    "P106-REL-001: repeated \"observation\".\nP106-REL-002: repeated \"observation\".";

struct SharedTokenProvider {
    inner: Provider,
    partial: bool,
}

#[async_trait]
impl acp::adapters::AcpAdapter for SharedTokenProvider {
    fn provider_name(&self) -> &str {
        "claude"
    }

    async fn execute(&self, req: ExecutionRequest) -> Result<ExecutionResult> {
        let mut reply = self.inner.execute(req.clone()).await?;
        for output in &mut reply.discovered_artifacts {
            if output.name.starts_with("proposal_review_")
                && output.name != "proposal_review_summary"
            {
                let mut value: Value = serde_json::from_slice(&output.content)?;
                value["issues"] = if req.agent_id == "proposal_reviewer_architect" {
                    json!(TEXT)
                } else {
                    json!([])
                };
                output.content = serde_json::to_vec(&value)?;
            }
            if output.name == "score_lift_backlog" {
                let inputs = req
                    .input_manifest
                    .as_ref()
                    .unwrap()
                    .workflow_records()
                    .unwrap();
                let corpus = inputs
                    .iter()
                    .find(|r| r.name == "review_corpus_bundle_v2")
                    .unwrap();
                let manifest: Value = serde_json::from_str(&corpus.content)?;
                let issues = manifest["source_issues"].as_array().unwrap();
                assert_eq!(issues.len(), 2);
                let mut backlog: Value = serde_json::from_slice(&output.content)?;
                let mut items = Vec::new();
                for issue in issues {
                    let mut source = issue["source"].clone();
                    source["run_id"] = json!(req.run_id);
                    let selected = manifest["selected_review_versions"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .find(|row| row["name"] == source["name"])
                        .unwrap();
                    let raw = selected["content"].as_str().unwrap();
                    let token = serde_json::to_string(TEXT)?;
                    let start = raw.find(&token).unwrap();
                    let selector = if issue["issue_id"] == "P106-REL-001" {
                        // Identical escaped observation bytes occur in both findings.
                        let repeated = r#"repeated \"observation\""#;
                        let second = token.rfind(repeated).unwrap();
                        assert_ne!(token.find(repeated).unwrap(), second);
                        let (from, to) = if self.partial {
                            (start + second, start + second + repeated.len())
                        } else {
                            (start, start + token.len())
                        };
                        json!({"type":"bytes","start":from,"end":to})
                    } else {
                        issue["selector"].clone()
                    };
                    items.push(json!({"id":issue["issue_id"],"required":true,"owner_class":"proposal_writer","status":"open","status_basis":"selected reliability review",
                        "source_issue_ids":[issue["issue_id"]],
                        "criteria":[{"criterion_id":issue["issue_id"],"required":true,
                        "source_issue_ids":[{"issue_id":issue["issue_id"],"source":source}],
                        "sources":[{"source":source,"selector":selector}]}]}));
                }
                backlog["items"] = json!(items);
                output.content = serde_json::to_vec(&backlog)?;
            }
        }
        Ok(reply)
    }
}

async fn check(transport: &str, partial: bool) -> Result<()> {
    let FrozenRun {
        pool, run_id, _dir, ..
    } = frozen_run(transport, false).await?;
    let state = Arc::new(Mutex::new(FlowState::default()));
    let adapter = SharedTokenProvider {
        inner: Provider {
            state: state.clone(),
            pool: pool.clone(),
            repair_aggregate: false,
        },
        partial,
    };
    let events = engine::event_bus::new_bus(128);
    let queue = WorkQueue::new(pool.clone());
    let orchestrator = Arc::new(Orchestrator::new(
        pool.clone(),
        events.clone(),
        queue.clone(),
    ));
    let runtime = Arc::new(acp::AcpRuntimeManager::new_with_adapters(vec![Arc::new(
        adapter,
    )]));
    let executor =
        BackgroundExecutor::new(pool.clone(), queue, orchestrator.clone(), runtime, events);
    let drain = async {
        loop {
            let result = Box::pin(executor.process_next_item()).await;
            if state.lock().unwrap().aggregates > 0 {
                let accepted = db::repos::review_context::readback(&pool, run_id).await?;
                let head = workflow_outputs::current_generation(&pool, run_id).await?;
                let backlog =
                    workflow_outputs::read_at(&pool, run_id, "score_lift_backlog", head).await?;
                if partial {
                    assert!(
                        accepted.passes.is_empty() && backlog.is_none(),
                        "{transport}: subrange of the second finding credited to the first"
                    );
                    assert!(format!("{:#}", result.unwrap_err()).contains("criterion evidence"));
                } else {
                    result?;
                    assert_eq!(accepted.passes[0].scope_plan.items.len(), 2);
                    assert!(backlog.is_some());
                }
                return Ok(());
            }
            if !result? {
                let due: Option<chrono::DateTime<chrono::Utc>> = sqlx::query_scalar(
                    "SELECT MIN(scheduled_at) FROM work_items WHERE run_id=$1 AND status='pending'",
                )
                .bind(run_id.to_string())
                .fetch_one(&pool)
                .await?;
                let wait = if let Some(due) = due {
                    (due - chrono::Utc::now()).to_std().unwrap_or_default()
                } else {
                    orchestrator.advance_run(run_id).await?;
                    std::time::Duration::ZERO
                };
                tokio::time::sleep(wait.max(std::time::Duration::from_millis(50))).await;
            }
        }
    };
    if let Ok(result) = tokio::time::timeout(std::time::Duration::from_secs(240), drain).await {
        return result;
    }
    let run = runs::find_by_id(&pool, run_id)
        .await?
        .context("missing fixture run")?;
    let stages: Vec<_> = stages::list_by_run(&pool, run_id)
        .await?
        .into_iter()
        .map(|s| (s.stage_id, s.status, s.attempt_number))
        .collect();
    let queue: Vec<_> = work_items::list_by_run(&pool, run_id)
        .await?
        .into_iter()
        .map(|w| (w.kind, w.stage_id, w.status, w.scheduled_at, w.last_error))
        .collect();
    anyhow::bail!("{transport} partial={partial}: aggregate deadline expired; run={run_id} status={:?} current={:?} stages={stages:?} queue={queue:?}", run.status, run.current_state)
}

fn run_shared_token(transport: &'static str) -> Result<()> {
    std::thread::Builder::new()
        .stack_size(16 * 1024 * 1024)
        .spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()?;
            runtime.block_on(check(transport, true))?;
            runtime.block_on(check(transport, false))
        })?
        .join()
        .expect("shared token fixture panicked")
}

#[test]
fn review_context_shared_token_files() -> Result<()> {
    run_shared_token("files")
}

#[test]
fn review_context_shared_token_versioned_api() -> Result<()> {
    run_shared_token("versioned_api")
}
