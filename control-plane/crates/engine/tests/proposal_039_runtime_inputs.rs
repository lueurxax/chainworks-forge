use domain::{
    agent::{AgentExecutionRuntimeFacts, AgentFailureKind, AgentOutputSettlement, AgentStatus},
    artifact_contracts::ArtifactSourceGenerationClaimKey,
    ids::{AgentExecutionId, StageExecutionId},
    mediation::OwnerKind,
    run::Run,
    run_carry_forward::{ContentDigest, EntryRole},
};
use engine::{
    contracts::{CapturedOutput, DeclaredOutput},
    event_bus,
    executor::{claim_next_invoke_agent_with_start, BackgroundExecutor},
    orchestrator::{build_task_prompt_for_runtime, resolve_path_template, Orchestrator},
    run_carry_forward::{
        inputs::{
            output_for_predicate, resolve_execution_input, resolve_task_inputs, InputOrigin,
            OutputResolution,
        },
        read_manifest, ManifestV1,
    },
    work_queue::WorkQueue,
};
use serde_json::{json, Value};
use std::{fs, path::Path, sync::Arc};
use uuid::Uuid;

#[allow(dead_code)]
mod p039_fixture;
use p039_fixture::{hex, Fixture};

async fn activated() -> (Fixture, ManifestV1, Run) {
    let f = Fixture::with_source_rename("renamed.txt")
        .await
        .with_rollout_seed()
        .await;
    let (svc, p, _, _, op) = f.service_prepare().await;
    let m = read_manifest(&op).await.unwrap();
    let res = f.activate(&svc, &p, &op).await;
    assert_eq!(res["status"], "accepted", "{res:#}");
    let run = db::repos::runs::find_by_id(&f.pool, m.successor.id)
        .await
        .unwrap()
        .unwrap();
    assert!(!m.workspace.checkout_root.join("product.txt").exists());
    assert_eq!(
        fs::read(m.workspace.checkout_root.join("renamed.txt")).unwrap(),
        b"dirty source\n"
    );
    (f, m, run)
}

fn make_executor(pool: &sqlx::PgPool) -> (BackgroundExecutor, Arc<Orchestrator>) {
    let (ev, q) = (event_bus::new_bus(32), WorkQueue::new(pool.clone()));
    let orch = Arc::new(Orchestrator::new(pool.clone(), ev.clone(), q.clone()));
    let acp = Arc::new(acp::AcpRuntimeManager::new_with_adapters(vec![]));
    (
        BackgroundExecutor::new(pool.clone(), q, orch.clone(), acp, ev),
        orch,
    )
}

#[allow(clippy::too_many_arguments)]
async fn import_out(
    exec: &BackgroundExecutor,
    run: &Run,
    state: &str,
    agent_id: &str,
    prov: &str,
    model: Option<&str>,
    stage: StageExecutionId,
    agent: AgentExecutionId,
    work: &str,
    claim: &ArtifactSourceGenerationClaimKey,
    sess: Option<&str>,
    out: &[DeclaredOutput],
    cap: &[CapturedOutput],
) {
    exec.p082_import_declared_contract_outputs_for_regression(
        out,
        cap,
        &run.workspace_root,
        run.id,
        state,
        agent_id,
        prov,
        model,
        stage,
        agent,
        work,
        claim,
        sess,
        AgentStatus::Completed,
        chrono::Utc::now(),
    )
    .await
    .unwrap();
}

fn stage_claim(
    run: &Run,
    stage: StageExecutionId,
    agent: AgentExecutionId,
    work: &str,
) -> ArtifactSourceGenerationClaimKey {
    ArtifactSourceGenerationClaimKey {
        run_id: run.id,
        owner_kind: OwnerKind::StageExecution,
        owner_id: stage.to_string(),
        stage_execution_id: Some(stage),
        agent_execution_id: agent,
        source_work_item_id: work.into(),
    }
}

async fn pred(
    f: &Fixture,
    run: &Run,
    m: &ManifestV1,
    name: &str,
) -> anyhow::Result<OutputResolution> {
    output_for_predicate(&f.pool, run, &m.target.plan, name).await
}

async fn res_in(
    f: &Fixture,
    run: &Run,
    m: &ManifestV1,
    name: &str,
) -> anyhow::Result<Option<engine::run_carry_forward::inputs::ResolvedInput>> {
    resolve_execution_input(&f.pool, run, &m.target.plan, name).await
}

async fn insert_stage_and_agent(
    pool: &sqlx::PgPool,
    run_id: domain::ids::RunId,
    stage_id: &str,
    label: &str,
    s_status: &str,
    agent_id: &str,
    provider: &str,
    a_status: &str,
) -> (StageExecutionId, AgentExecutionId) {
    let (stage, agent, now) = (
        StageExecutionId::new(),
        AgentExecutionId::new(),
        chrono::Utc::now().to_rfc3339(),
    );
    pg_test_support::execute!(pool, "INSERT INTO stage_executions(id,run_id,stage_id,label,status,iteration,attempt_number,started_at,completed_at) VALUES (?,?,?,?,?,0,1,?,?)", stage.to_string(), run_id.to_string(), stage_id, label, s_status, &now, &now);
    pg_test_support::execute!(pool, "INSERT INTO agent_executions(id,stage_execution_id,agent_id,provider,status,started_at,completed_at,owner_kind,owner_id) VALUES (?,?,?,?,?,?,?,'stage_execution',?)", agent.to_string(), stage.to_string(), agent_id, provider, a_status, &now, &now, stage.to_string());
    (stage, agent)
}

#[tokio::test]
async fn installed_seed_and_human_findings_reach_review_and_planner_without_output_authority() {
    let (f, m, run) = activated().await;
    let mut task = m.target.plan.states["state_4_proposal_reviewed"].tasks[0].clone();
    task.inputs = vec!["proposal_current".into(), "audit_report".into()];
    let before = pg_test_support::scalar!(i64; &f.pool, "SELECT COUNT(*) FROM artifacts");
    let ctx = resolve_task_inputs(&f.pool, &run, &m.target.plan, &task)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        ctx.inputs["proposal_current"].as_ref().unwrap().origin,
        InputOrigin::ExecutionSeed
    );
    assert!(ctx.inputs["audit_report"].is_none() && ctx.references.len() == 1);
    assert!(
        ctx.references[0].content.contains("scope undecided")
            && ctx.references[0]
                .name
                .starts_with("carry_forward_reference/")
            && ctx.references[0].origin == InputOrigin::ReferenceOnly
    );
    for name in ["proposal_current", "audit_report", "approved_proposal"] {
        assert!(matches!(
            output_for_predicate(&f.pool, &run, &m.target.plan, name)
                .await
                .unwrap(),
            OutputResolution::Missing
        ));
    }
    let idea = db::repos::ideas::find_by_id(&f.pool, run.idea_id)
        .await
        .unwrap()
        .unwrap();
    let prompt = build_task_prompt_for_runtime(
        &f.pool,
        &task,
        &m.target.plan,
        &run,
        Some(&idea),
        None,
        None,
        false,
    )
    .await
    .unwrap();
    assert!(
        prompt.contains("carry_forward_reference/")
            && prompt.contains("scope undecided")
            && prompt.contains("not approval, waiver, gate evidence, or a current provider output")
    );
    let mut prun = run.clone();
    prun.current_state = Some("state_7_implementation_started".into());
    let planner = &m.target.plan.states["state_7_implementation_started"].tasks[0];
    assert!(build_task_prompt_for_runtime(
        &f.pool,
        planner,
        &m.target.plan,
        &prun,
        Some(&idea),
        None,
        None,
        false
    )
    .await
    .unwrap()
    .contains("scope undecided"));
    assert_eq!(
        before,
        pg_test_support::scalar!(i64; &f.pool, "SELECT COUNT(*) FROM artifacts")
    );
}

async fn provider_artifact(
    f: &Fixture,
    run: &Run,
    path: &Path,
    bytes: &[u8],
    valid: bool,
) -> String {
    let (stage, agent, id) = (
        Uuid::new_v4().to_string(),
        Uuid::new_v4().to_string(),
        Uuid::new_v4().to_string(),
    );
    pg_test_support::execute!(&f.pool, "INSERT INTO stage_executions(id,run_id,stage_id,label,status,iteration,attempt_number,started_at) VALUES (?,?,'state_5_proposal_refined','Refine','completed',0,1,'2026-09-20T02:00:00Z')", &stage, run.id.to_string());
    pg_test_support::execute!(&f.pool, "INSERT INTO agent_executions(id,stage_execution_id,agent_id,status,provider,started_at,completed_at) VALUES (?,?,'proposal_writer','completed','fixture','2026-09-20T02:00:00Z','2026-09-20T02:01:00Z')", &agent, &stage);
    pg_test_support::execute!(&f.pool, "INSERT INTO agent_execution_runtime_facts(agent_execution_id,output_settlement,valid_required_outputs,created_at,updated_at) VALUES (?,?,?,'2026-09-20T02:01:00Z','2026-09-20T02:01:00Z')", &agent, if valid {"valid_outputs_from_completed_execution"} else {"invalid_required_outputs"}, valid);
    pg_test_support::execute!(&f.pool, "INSERT INTO artifacts(id,run_id,stage_id,agent_id,name,contract_id,format,file_path,checksum_sha256,size_bytes,provider,agent_execution_id,created_at) VALUES (?,?,'state_5_proposal_refined','proposal_writer','proposal_current','proposal_current','markdown',?,?,?,'fixture',?,?)", &id, run.id.to_string(), path.to_str().unwrap(), hex(&ContentDigest::of(bytes)), bytes.len() as i64, agent, if valid {"2026-09-20T02:01:00Z"} else {"2026-09-20T03:01:00Z"});
    id
}

#[tokio::test]
async fn production_declared_output_persistence_feeds_successor_input_without_metadata_repair() {
    let (f, m, run) = activated().await;
    let st = "state_5_proposal_refined";
    let prov = &m.target.plan.states[st].tasks[0].agent.provider;
    let (stage, agent) = insert_stage_and_agent(
        &f.pool,
        run.id,
        st,
        "Refine",
        "running",
        "proposal_writer",
        prov,
        "running",
    )
    .await;
    let path = m
        .workspace
        .metadata_root
        .join("proposals/current/proposal.md");
    let bytes = b"# Fresh ordinary refinement\nProduced after activation.\n".to_vec();
    fs::write(&path, &bytes).unwrap();
    let out = DeclaredOutput {
        output_name: "proposal_current".into(),
        target_path: path.to_str().unwrap().into(),
        schema: None,
        reuse_policy: None,
        companion_output_name: None,
        companion_path: None,
    };
    let cap = CapturedOutput {
        declared: out.clone(),
        machine_bytes: Some(bytes.clone()),
        companion_bytes: None,
    };
    let (exec, _) = make_executor(&f.pool);
    let claim = stage_claim(&run, stage, agent, "p039-production-output");
    import_out(
        &exec,
        &run,
        st,
        "proposal_writer",
        prov,
        None,
        stage,
        agent,
        "p039-production-output",
        &claim,
        None,
        &[out],
        &[cap],
    )
    .await;
    let rows = db::repos::artifacts::list_by_run(&f.pool, run.id)
        .await
        .unwrap();
    let produced = rows.iter().find(|a| a.name == "proposal_current").unwrap();
    assert_eq!(
        produced.checksum_sha256.as_deref(),
        Some(hex(&ContentDigest::of(&bytes)))
    );
    assert_eq!(produced.contract_id, format!("{prov}.output"));
    assert_eq!(
        produced.agent_execution_id.as_deref(),
        Some(agent.to_string()).as_deref()
    );
    assert!(
        !db::repos::agent_execution_runtime_facts::find_by_execution_id(&f.pool, agent)
            .await
            .unwrap()
            .unwrap()
            .valid_required_outputs
    );
    let res = res_in(&f, &run, &m, "proposal_current")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        (res.content.as_bytes(), res.origin, res.artifact_id),
        (
            bytes.as_slice(),
            InputOrigin::ProviderOutput,
            Some(produced.id)
        )
    );
    assert!(matches!(
        pred(&f, &run, &m, "proposal_current").await.unwrap(),
        OutputResolution::Output(_)
    ));
    for (chg, rst) in [
        ("UPDATE agent_executions SET status='failed' WHERE id=?", "UPDATE agent_executions SET status='completed' WHERE id=?"),
        ("UPDATE agent_execution_runtime_facts SET failure_kind='provider_error' WHERE agent_execution_id=?", "UPDATE agent_execution_runtime_facts SET failure_kind=NULL WHERE agent_execution_id=?"),
        ("UPDATE agent_execution_runtime_facts SET output_settlement='invalid_required_outputs' WHERE agent_execution_id=?", "UPDATE agent_execution_runtime_facts SET output_settlement='valid_outputs_from_completed_execution' WHERE agent_execution_id=?"),
    ] {
        sqlx::query(sqlx::AssertSqlSafe(chg)).bind(agent.to_string()).execute(&f.pool).await.unwrap();
        assert!(matches!(pred(&f, &run, &m, "proposal_current").await.unwrap(), OutputResolution::Missing));
        sqlx::query(sqlx::AssertSqlSafe(rst)).bind(agent.to_string()).execute(&f.pool).await.unwrap();
    }
    pg_test_support::execute!(
        &f.pool,
        "UPDATE stage_executions SET stage_id='state_7_implementation_started' WHERE id=?",
        stage.to_string()
    );
    assert!(pred(&f, &run, &m, "proposal_current")
        .await
        .unwrap_err()
        .to_string()
        .contains("undeclared plain output"));
    pg_test_support::execute!(
        &f.pool,
        "UPDATE stage_executions SET stage_id='state_5_proposal_refined' WHERE id=?",
        stage.to_string()
    );
    fs::write(&path, b"unregistered changed proposal").unwrap();
    assert!(pred(&f, &run, &m, "proposal_current").await.is_err());
}

#[tokio::test]
async fn production_mixed_review_outputs_feed_the_gate_without_aggregate_fact_repair() {
    for bad_sibling in [None, Some("missing"), Some("invalid")] {
        let (f, m, run) = activated().await;
        let st = "state_4_proposal_reviewed";
        let task = m.target.plan.states[st]
            .tasks
            .iter()
            .find(|t| t.task_name == "aggregate_proposal_reviews")
            .unwrap();
        let (stage, agent) = insert_stage_and_agent(
            &f.pool,
            run.id,
            st,
            "Review",
            "completed",
            &task.agent.agent_id,
            &task.agent.provider,
            "running",
        )
        .await;
        let summary = json!({"average_score":10,"aggregate_score":10,"min_individual_score":10,"blocker_count":0,"blocking_issues":[],"blocking_required_changes":[],"advisory_follow_ups":[],"recurring_themes":[],"summary":"Fresh review passed","decision":"approved","pass":true});
        let payloads = json!({
            "proposal_review_summary": summary,
            "review_corpus_bundle_v2": {"selected_review_artifacts":[],"selected_reviewer_ids":[],"reviewer_count":0,"selection_plan_hash":"fixture","selection_plan":{},"legacy_fixed_mode":false},
            "score_lift_backlog": {"review_pass_id":"fresh-review","source_proposal_artifact":"proposal_current","items":[]},
            "proposal_fact_digest": {"proposal_revision_id":"fresh","claims":[]},
            "reviewer_scope_plan": {"scopes":[]}, "orchestrator_summary": {"summary":"Fresh complete review"}, "run_state": {"advisory":true}
        });
        let (mut outputs, mut captured) = (Vec::new(), Vec::new());
        for name in &task.outputs {
            assert!(payloads.get(name).is_some(), "missing fixture: {name}");
            let path = resolve_path_template(
                &m.target.plan.artifact_paths[name],
                &run.workspace_root,
                run.chainworks_meta_root.as_deref(),
            );
            fs::create_dir_all(Path::new(&path).parent().unwrap()).unwrap();
            let output = DeclaredOutput {
                output_name: name.clone(),
                target_path: path.clone(),
                schema: task.output_schemas.get(name).cloned(),
                reuse_policy: None,
                companion_output_name: None,
                companion_path: None,
            };
            let bytes = match (name.as_str(), bad_sibling) {
                ("score_lift_backlog", Some("missing")) => None,
                ("score_lift_backlog", Some("invalid")) => Some(b"{invalid".to_vec()),
                _ => Some(serde_json::to_vec(&payloads[name]).unwrap()),
            };
            if let Some(b) = &bytes {
                fs::write(&path, b).unwrap();
            }
            captured.push(CapturedOutput {
                declared: output.clone(),
                machine_bytes: bytes,
                companion_bytes: None,
            });
            outputs.push(output);
        }
        assert!(outputs.iter().any(|o| o.schema.is_none()));
        let (exec, orch) = make_executor(&f.pool);
        let claim = stage_claim(&run, stage, agent, "mixed-review");
        import_out(
            &exec,
            &run,
            st,
            &task.agent.agent_id,
            &task.agent.provider,
            None,
            stage,
            agent,
            "mixed-review",
            &claim,
            None,
            &outputs,
            &captured,
        )
        .await;
        assert!(
            !db::repos::agent_execution_runtime_facts::find_by_execution_id(&f.pool, agent)
                .await
                .unwrap()
                .unwrap()
                .valid_required_outputs
        );
        let resolved = pred(&f, &run, &m, "proposal_review_summary").await.unwrap();
        if bad_sibling.is_some() {
            assert!(matches!(resolved, OutputResolution::Missing));
            continue;
        }
        let OutputResolution::Output(resolved) = resolved else {
            panic!("summary missing")
        };
        assert_eq!(
            (
                resolved.origin,
                serde_json::from_str::<Value>(&resolved.content).unwrap()
            ),
            (InputOrigin::ProviderOutput, summary)
        );
        orch.advance_run(run.id).await.unwrap();
        let next = db::repos::runs::find_by_id(&f.pool, run.id)
            .await
            .unwrap()
            .unwrap()
            .current_state;
        assert_eq!(next.as_deref(), Some("state_6_implementation_approval"));
        let artifact = resolved.artifact_id.unwrap();
        pg_test_support::execute!(&f.pool, "DELETE FROM active_artifact_contracts WHERE run_id=? AND contract_id='proposal_review_summary_v2'", run.id.to_string());
        assert!(
            pred(&f, &run, &m, "proposal_review_summary").await.is_err(),
            "{artifact}"
        );
    }
}

#[tokio::test]
async fn ordinary_frozen_provider_fallback_output_is_readable_only_with_bound_dispatch() {
    let (f, m, run) = activated().await;
    let st = "state_5_proposal_refined";
    let task = &m.target.plan.states[st].tasks[0];
    let (_, failed) = insert_stage_and_agent(
        &f.pool,
        run.id,
        "state_2_proposal_created",
        "Prior proposal",
        "failed",
        &task.agent.agent_id,
        &task.agent.provider,
        "failed",
    )
    .await;
    let mut facts = AgentExecutionRuntimeFacts::defaults_for(failed, chrono::Utc::now());
    facts.failure_kind = Some(AgentFailureKind::MissingRequiredOutputs);
    facts.output_settlement = AgentOutputSettlement::MissingRequiredOutputs;
    db::repos::agent_execution_runtime_facts::upsert(&f.pool, &facts)
        .await
        .unwrap();
    pg_test_support::execute!(
        &f.pool,
        "UPDATE runs SET current_state='state_5_proposal_refined' WHERE id=?",
        run.id.to_string()
    );
    let run = db::repos::runs::find_by_id(&f.pool, run.id)
        .await
        .unwrap()
        .unwrap();
    let (exec, orch) = make_executor(&f.pool);
    orch.advance_run(run.id).await.unwrap();
    assert!(db::repos::work_items::list_by_run(&f.pool, run.id)
        .await
        .unwrap()
        .iter()
        .any(|i| i.kind == db::work_item::WorkItemKind::InvokeAgent));
    let past = (chrono::Utc::now() - chrono::Duration::seconds(2)).to_rfc3339();
    pg_test_support::execute!(&f.pool, "UPDATE work_items SET scheduled_at=? WHERE run_id=? AND kind='invoke_agent' AND status='pending'", past, run.id.to_string());
    let claimed = claim_next_invoke_agent_with_start(&f.pool)
        .await
        .unwrap()
        .unwrap();
    let item = db::repos::work_items::find_by_id(&f.pool, &claimed.work_item_id)
        .await
        .unwrap()
        .unwrap();
    let payload: Value = serde_json::from_str(&item.payload_json).unwrap();
    let prov = payload["provider"].as_str().unwrap();
    assert_ne!(prov, task.agent.provider);
    assert_eq!(
        payload["provider_health_fallback"]["failed_agent_execution_id"],
        failed.to_string()
    );
    let outputs: Vec<DeclaredOutput> =
        serde_json::from_value(payload["declared_outputs"].clone()).unwrap();
    let bytes = b"# Proposal written by the authorized fallback\n".to_vec();
    let captured: Vec<_> = outputs
        .iter()
        .map(|output| {
            let content = if output.output_name == "proposal_current" {
                bytes.clone()
            } else {
                let mut v = serde_json::Map::new();
                if let Some(s) = &output.schema {
                    for n in &s.required_fields {
                        v.insert(n.clone(), json!([]));
                    }
                }
                serde_json::to_vec(&v).unwrap()
            };
            fs::create_dir_all(Path::new(&output.target_path).parent().unwrap()).unwrap();
            fs::write(&output.target_path, &content).unwrap();
            CapturedOutput {
                declared: output.clone(),
                machine_bytes: Some(content),
                companion_bytes: None,
            }
        })
        .collect();
    import_out(
        &exec,
        &run,
        st,
        &task.agent.agent_id,
        prov,
        payload["model"].as_str(),
        claimed.stage_execution_id,
        claimed.agent_execution_id,
        &claimed.work_item_id,
        &claimed.artifact_claim_key,
        claimed.session_generation_id.as_deref(),
        &outputs,
        &captured,
    )
    .await;
    let res = res_in(&f, &run, &m, "proposal_current")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        (res.origin, res.content.as_bytes()),
        (InputOrigin::ProviderOutput, bytes.as_slice())
    );
    for ptr in [
        "/provider_health_fallback",
        "/backend_profile_id",
        "/p058_claimed/agent_execution_id",
    ] {
        let mut changed = payload.clone();
        *changed.pointer_mut(ptr).unwrap() = json!("unbound");
        pg_test_support::execute!(
            &f.pool,
            "UPDATE work_items SET payload_json=? WHERE id=?",
            changed.to_string(),
            &claimed.work_item_id
        );
        assert!(
            res_in(&f, &run, &m, "proposal_current").await.is_err(),
            "{ptr}"
        );
        pg_test_support::execute!(
            &f.pool,
            "UPDATE work_items SET payload_json=? WHERE id=?",
            &item.payload_json,
            &claimed.work_item_id
        );
    }
}

#[tokio::test]
async fn valid_successor_output_wins_but_newer_invalid_output_does_not_gain_authority() {
    let (f, m, run) = activated().await;
    let seed = p039_fixture::input_by_role(&m, EntryRole::ExecutionSeed);
    let path = m.workspace.metadata_root.join(&seed.target_relative_path);
    let fresh = b"# Fresh proposal\nCurrent successor output.\n";
    fs::write(&path, fresh).unwrap();
    provider_artifact(&f, &run, &path, fresh, true).await;
    let task = &m.target.plan.states["state_4_proposal_reviewed"].tasks[0];
    let ctx = resolve_task_inputs(&f.pool, &run, &m.target.plan, task)
        .await
        .unwrap()
        .unwrap();
    let input = ctx.inputs["proposal_current"].as_ref().unwrap();
    assert_eq!(
        (input.origin, input.content.as_bytes()),
        (InputOrigin::ProviderOutput, fresh.as_slice())
    );
    provider_artifact(
        &f,
        &run,
        &path,
        b"invalid candidate never materialized",
        false,
    )
    .await;
    let ctx = resolve_task_inputs(&f.pool, &run, &m.target.plan, task)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        ctx.inputs["proposal_current"]
            .as_ref()
            .unwrap()
            .content
            .as_bytes(),
        fresh
    );
    assert!(matches!(
        output_for_predicate(&f.pool, &run, &m.target.plan, "proposal_current")
            .await
            .unwrap(),
        OutputResolution::Output(_)
    ));
    fs::write(&path, "unvalidated replacement").unwrap();
    assert!(resolve_task_inputs(&f.pool, &run, &m.target.plan, task)
        .await
        .is_err());
    assert!(
        output_for_predicate(&f.pool, &run, &m.target.plan, "proposal_current")
            .await
            .is_err()
    );
}

#[tokio::test]
async fn installed_input_tamper_and_reference_alias_cannot_become_normal_input() {
    let (f, m, run) = activated().await;
    let task = &m.target.plan.states["state_4_proposal_reviewed"].tasks[0];
    let reference = p039_fixture::input_by_role(&m, EntryRole::ReferenceOnly);
    sqlx::query("UPDATE run_continuation_inputs SET target_relative_path='proposals/current/proposal.md' WHERE input_id=?")
        .bind(reference.input_id.to_string()).execute(&f.pool).await.expect_err("unique operation path");
    pg_test_support::execute!(
        &f.pool,
        "UPDATE run_continuation_inputs SET source_schema='unknown' WHERE input_id=?",
        reference.input_id.to_string()
    );
    assert!(resolve_task_inputs(&f.pool, &run, &m.target.plan, task)
        .await
        .is_err());
}

#[tokio::test]
async fn missing_uninstalled_changed_and_symlinked_seed_fail_closed() {
    let (f, m, run) = activated().await;
    let seed = p039_fixture::input_by_role(&m, EntryRole::ExecutionSeed);
    let path = m.workspace.metadata_root.join(&seed.target_relative_path);
    let original = fs::read(&path).unwrap();
    let sel = resolve_execution_input(&f.pool, &run, &m.target.plan, "proposal_current")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        (sel.origin, sel.content.as_bytes()),
        (InputOrigin::ExecutionSeed, original.as_slice())
    );
    assert!(
        resolve_execution_input(&f.pool, &run, &m.target.plan, "audit_report")
            .await
            .unwrap()
            .is_none()
    );
    let mut wrong_root = run.clone();
    wrong_root.chainworks_meta_root = Some(f.metadata.to_string_lossy().into_owned());
    assert!(
        resolve_execution_input(&f.pool, &wrong_root, &m.target.plan, "proposal_current")
            .await
            .is_err()
    );
    fs::write(&path, "changed without a validated new output").unwrap();
    assert!(
        resolve_execution_input(&f.pool, &run, &m.target.plan, "proposal_current")
            .await
            .is_err()
    );
    fs::remove_file(&path).unwrap();
    assert!(
        resolve_execution_input(&f.pool, &run, &m.target.plan, "proposal_current")
            .await
            .is_err()
    );
    let outside = f.owned.join("outside-seed.txt");
    fs::write(&outside, &original).unwrap();
    std::os::unix::fs::symlink(&outside, &path).unwrap();
    assert!(
        resolve_execution_input(&f.pool, &run, &m.target.plan, "proposal_current")
            .await
            .is_err()
    );
    fs::remove_file(&path).unwrap();
    fs::write(&path, &original).unwrap();
    pg_test_support::execute!(
        &f.pool,
        "UPDATE run_continuation_inputs SET installed=0,successor_run_id=NULL WHERE input_id=?",
        seed.input_id.to_string()
    );
    assert!(
        resolve_execution_input(&f.pool, &run, &m.target.plan, "proposal_current")
            .await
            .is_err()
    );
}

#[tokio::test]
async fn requested_valid_new_output_need_not_be_an_installed_logical_name() {
    let (f, m, run) = activated().await;
    assert!(!m
        .inputs
        .iter()
        .any(|i| i.target_logical_name == "implementation_plan"));
    let path = m.workspace.metadata_root.join("implementation/plan.md");
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let bytes = b"# Current implementation plan\nValidated in the successor.\n";
    fs::write(&path, bytes).unwrap();
    let id = provider_artifact(&f, &run, &path, bytes, true).await;
    pg_test_support::execute!(&f.pool, "UPDATE artifacts SET name='implementation_plan',contract_id='implementation_plan' WHERE id=?", id);
    let mut task = m.target.plan.states["state_7_implementation_started"].tasks[0].clone();
    task.inputs = vec!["implementation_plan".into(), "approved_proposal".into()];
    let ctx = resolve_task_inputs(&f.pool, &run, &m.target.plan, &task)
        .await
        .unwrap()
        .unwrap();
    let input = ctx.inputs["implementation_plan"].as_ref().unwrap();
    assert_eq!(
        (input.origin, input.content.as_bytes()),
        (InputOrigin::ProviderOutput, bytes.as_slice())
    );
    assert!(ctx.inputs["approved_proposal"].is_none());
}

#[tokio::test]
async fn mandatory_reference_content_is_hash_bound_and_never_silently_omitted() {
    let (f, m, run) = activated().await;
    let task = &m.target.plan.states["state_4_proposal_reviewed"].tasks[0];
    let reference = p039_fixture::input_by_role(&m, EntryRole::ReferenceOnly);
    fs::write(
        m.workspace
            .metadata_root
            .join(&reference.target_relative_path),
        "findings removed",
    )
    .unwrap();
    assert!(resolve_task_inputs(&f.pool, &run, &m.target.plan, task)
        .await
        .is_err());
}
