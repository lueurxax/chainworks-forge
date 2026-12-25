use super::*;
use crate::review_context_handoff as handoff;
use db::repos::workflow_outputs::{self, CommitOutputs};
use serde_json::{json, Value};
use std::collections::BTreeMap;

async fn publish(
    pool: &sqlx::PgPool,
    run: RunId,
    stage: StageExecutionId,
    key: &str,
    values: BTreeMap<String, String>,
) -> i64 {
    let frontier = workflow_outputs::current_generation(pool, run)
        .await
        .unwrap();
    workflow_outputs::commit(
        pool,
        &CommitOutputs {
            run_id: run,
            stage_execution_id: &stage.to_string(),
            agent_execution_id: None,
            expected_generation: frontier,
            idempotency_key: key,
            inputs: &[],
            outputs: &values,
        },
    )
    .await
    .unwrap()
}

async fn fixture() -> (
    sqlx::PgPool,
    domain::run::Run,
    RunPlan,
    StageExecution,
    Value,
) {
    fixture_with_contents(false, true).await
}

async fn fixture_with_contents(
    retain: bool,
    with_issues: bool,
) -> (
    sqlx::PgPool,
    domain::run::Run,
    RunPlan,
    StageExecution,
    Value,
) {
    let pool = test_pool().await;
    let run = test_run(RunId::new());
    ideas::insert(&pool, &test_idea(run.idea_id)).await.unwrap();
    runs::insert(&pool, &run).await.unwrap();
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
    let dir = tempfile::tempdir().unwrap();
    let workflow_path = dir.path().join("workflow.yaml");
    let yaml = std::fs::read_to_string(root.join("examples/workflows/full-mvp-live.yaml"))
        .unwrap()
        .replacen(
            "workflow:\n",
            "workflow:\n  review_context_contract_version: v1\n",
            1,
        );
    std::fs::write(&workflow_path, yaml).unwrap();
    let mut plan = workflow::compiler::compile(
        workflow_path.to_str().unwrap(),
        root.join("examples/agents/agents.yaml").to_str().unwrap(),
    )
    .unwrap();
    sqlx::query("UPDATE runs SET workflow_snapshot_json=$1,workflow_snapshot_hash=$2,catalog_snapshot_json=$3,catalog_snapshot_hash=$4 WHERE id=$5")
        .bind(&plan.workflow_snapshot_json).bind(&plan.workflow_snapshot_hash)
        .bind(&plan.catalog_snapshot_json).bind(&plan.catalog_snapshot_hash).bind(run.id.to_string())
        .execute(&pool).await.unwrap();
    // These handoff tests do not exercise mission prompt formatting.
    plan.mission_context_version = None;
    let source = StageExecutionId::new();
    let writer = StageExecutionId::new();
    for (id, state) in [
        (source, "state_4_proposal_reviewed"),
        (writer, "state_5_proposal_refined"),
    ] {
        sqlx::query("INSERT INTO stage_executions(id,run_id,stage_id,label,status,started_at) VALUES($1,$2,$3,$4,'running',$5)")
            .bind(id.to_string()).bind(run.id.to_string()).bind(state).bind(state).bind(Utc::now().to_rfc3339()).execute(&pool).await.unwrap();
    }
    let mut values = BTreeMap::from([
        ("proposal_current".into(), "Full editable proposal".into()),
        ("idea_brief".into(), "Original goal".into()),
    ]);
    for (name, id) in [
        ("source-1", "one"),
        ("source-2", "two"),
        ("source-3", "three"),
    ] {
        values.insert(
            name.into(),
            if with_issues && name == "source-1" {
                // Both observations contain the same scalar bytes at distinct offsets.
                json!({"issues":[{"issue_id":id},{"note":id}]}).to_string()
            } else if with_issues {
                json!({"issues":[{"issue_id":id}]}).to_string()
            } else {
                json!({"issues":[]}).to_string()
            },
        );
    }
    let gen = publish(&pool, run.id, source, "original", values).await;
    let proposal = workflow_outputs::read_at(&pool, run.id, "proposal_current", gen)
        .await
        .unwrap()
        .unwrap();
    let mut sources = Vec::new();
    let mut issues = Vec::new();
    for name in ["source-1", "source-2", "source-3"] {
        let review = workflow_outputs::read_at(&pool, run.id, name, gen)
            .await
            .unwrap()
            .unwrap();
        let reference = handoff::InputRef::from(&review);
        issues.extend(handoff::source_issues(
            &reference,
            &serde_json::from_str::<Value>(&review.content).unwrap(),
        ).unwrap());
        let mut value = serde_json::to_value(reference).unwrap();
        if retain {
            value["content"] = json!(review.content);
        }
        sources.push(value);
    }
    let stage = stages::find_by_id(&pool, source).await.unwrap().unwrap();
    let corpus = json!({"review_context_contract_version":"v1","run_id":run.id,"review_pass_id":source,"stage_execution_id":source,
        "attempt_number":stage.attempt_number,"reviewed_proposal":handoff::InputRef::from(&proposal),
        "selected_review_versions":sources,"source_issues":issues});
    let gen = publish(
        &pool,
        run.id,
        source,
        "system-corpus",
        BTreeMap::from([(handoff::CORPUS.into(), corpus.to_string())]),
    )
    .await;
    let record = workflow_outputs::read_at(&pool, run.id, handoff::CORPUS, gen)
        .await
        .unwrap()
        .unwrap();
    let reference = handoff::corpus_ref(&record, &corpus);
    let summary = json!({"review_pass_id":source,"review_corpus_ref":reference,"average_score":8.5,"min_individual_score":8.0,"blocker_count":0});
    let backlog = json!({"review_pass_id":source,"review_corpus_ref":reference,"items":if with_issues{json!([{"id":"merged","source_issue_ids":["one","two","three"],"required":true,"owner_class":"proposal_writer","status":"open","status_basis":"selected reviews"}])}else{json!([])}});
    let values = BTreeMap::from([
        ("proposal_review_summary".into(), summary.to_string()),
        ("score_lift_backlog".into(), backlog.to_string()),
        ("proposal_fact_digest".into(), "Digest".into()),
        ("run_state".into(), "Persisted run context".into()),
    ]);
    handoff::validate_review_acceptance(&pool, run.id, &source.to_string(), gen, &values)
        .await
        .unwrap();
    publish(&pool, run.id, source, "accepted-pass", values).await;
    let source_state = "state_4_proposal_reviewed";
    let target = "state_5_proposal_refined";
    let selected = format!("{source_state}__to__{target}__0");
    handoff::pin_writer_transition(&pool, run.id, source_state, target, &selected, &plan)
        .await
        .unwrap();
    workflow_conflicts::upsert_transition_cursor(
        &pool,
        &WorkflowTransitionCursorRecord {
            schema_version: WorkflowTransitionCursorRecord::SCHEMA_VERSION.into(),
            run_id: run.id.to_string(),
            current_state_id: source_state.into(),
            cursor_status: "graph_transition_selected".into(),
            resume_policy: "continue_from_selected_transition".into(),
            selected_transition_id: Some(selected),
            selected_next_state_id: Some(target.into()),
            conflict_id: None,
            conflict_fingerprint: None,
            candidate_transition_hash: Some("accepted-selection".into()),
            terminal_failure_reason: None,
            updated_at: Utc::now(),
        },
    )
    .await
    .unwrap();
    runs::update_current_state(&pool, run.id, "state_5_proposal_refined")
        .await
        .unwrap();
    let stage = stages::find_by_id(&pool, writer).await.unwrap().unwrap();
    (pool, run, plan, stage, corpus)
}

#[tokio::test]
async fn review_context_aggregate_reconstruction_atomically_closes_admission() {
    let (pool, run, _, _, manifest) = fixture_with_contents(true, true).await;
    let corpus = crate::workflow_records::latest(&pool, run.id, handoff::CORPUS)
        .await
        .unwrap()
        .unwrap();
    let reference = &manifest["selected_review_versions"][0];
    sqlx::query(
        "UPDATE review_context_admission SET enabled=1,reason='test_open' WHERE singleton=1",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query("DELETE FROM workflow_output_versions WHERE run_id=$1 AND name=$2 AND generation=$3")
        .bind(run.id.to_string())
        .bind(reference["name"].as_str().unwrap())
        .bind(reference["producing_generation"].as_i64().unwrap())
        .execute(&pool)
        .await
        .unwrap();
    // A crash-equivalent failure while persisting the diagnosis must expose
    // neither the restored projection nor a partial admission update.
    let reject_source_diagnosis=crate::pg_fixture::WriteProbe::install(&pool,"publication_guards","UPDATE",
        "NEW.relation='control_stage_executions' AND ((OLD.facts->'validation_failure_json' IS DISTINCT FROM NEW.facts->'validation_failure_json'))","RAISE EXCEPTION 'diagnosis write unavailable'").await.unwrap();
    let failure = handoff::verified_corpus(&pool, run.id, &corpus).await.unwrap_err();
    assert!(format!("{failure:#}").contains("diagnosis write unavailable"));
    let rows: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM workflow_output_versions WHERE run_id=$1 AND name=$2 AND generation=$3")
        .bind(run.id.to_string()).bind(reference["name"].as_str().unwrap()).bind(reference["producing_generation"].as_i64().unwrap())
        .fetch_one(&pool).await.unwrap();
    assert_eq!(rows, 0);
    assert!(db::repos::review_context_admission::readback(&pool).await.unwrap().enabled);
    reject_source_diagnosis.remove().await.unwrap();
    handoff::verified_corpus(&pool, run.id, &corpus)
        .await
        .unwrap();
    let admission = db::repos::review_context_admission::readback(&pool)
        .await
        .unwrap();
    assert!(
        !admission.enabled,
        "restoring before the aggregator must close new enrollment"
    );
    let stage = stages::find_by_id(&pool, corpus.stage_execution_id.parse().unwrap())
        .await
        .unwrap()
        .unwrap();
    let diagnosis: Value =
        serde_json::from_str(stage.validation_failure_json.as_deref().unwrap()).unwrap();
    assert_eq!(
        diagnosis["selection_source_reconstruction"]["review_pass_id"],
        manifest["review_pass_id"]
    );
    assert_eq!(
        diagnosis["selection_source_reconstruction"]["attempt_number"],
        1
    );
    assert_eq!(
        diagnosis["selection_source_reconstruction"]["manifest_generation"],
        corpus.generation
    );
}

#[tokio::test]
async fn review_context_explicit_evidence_belongs_to_its_declared_issue_fragment() {
    let (pool, run, _, _, manifest) = fixture_with_contents(true, true).await;
    let corpus = crate::workflow_records::latest(&pool, run.id, handoff::CORPUS)
        .await
        .unwrap()
        .unwrap();
    let reference = handoff::corpus_ref(&corpus, &manifest);
    let mut criteria = Vec::new();
    for issue in manifest["source_issues"].as_array().unwrap() {
        let mut source = issue["source"].clone();
        source["run_id"] = json!(run.id);
        criteria.push(json!({"criterion_id":issue["issue_id"],"required":true,"sources":[{"source":source,"selector":issue["selector"]}],
            "source_issue_ids":[{"issue_id":issue["issue_id"],"source":source}]}));
    }
    let pointer = |path| json!({"type":"json_pointer","pointer":path});
    let source = criteria[0]["sources"][0]["source"].clone();
    let original = manifest["selected_review_versions"][0]["content"].as_str().unwrap();
    let selected_offset = original.find(r#""one""#).unwrap();
    let sibling_offset = original.rfind(r#""one""#).unwrap();
    assert_ne!(selected_offset, sibling_offset);
    let span = |offset: usize| json!({"type":"bytes","start":offset,"end":offset+5});
    for (selectors, accepted) in [
        (vec![pointer("/issues/0/issue_id")], true),
        (vec![span(selected_offset)], true),
        (vec![pointer("/issues")], false),
        (vec![pointer("/issues/1")], false),
        (vec![span(sibling_offset)], false),
        (vec![pointer("/issues/0"), pointer("/issues/1/note")], false),
    ] {
        criteria[0]["sources"] = json!(selectors.into_iter().map(|selector| json!({"source":source,"selector":selector})).collect::<Vec<_>>());
        let outputs=BTreeMap::from([("proposal_review_summary".into(),json!({"review_pass_id":manifest["review_pass_id"],"review_corpus_ref":reference}).to_string()),
        ("score_lift_backlog".into(),json!({"review_pass_id":manifest["review_pass_id"],"review_corpus_ref":reference,"items":[{"id":"merged","required":true,"owner_class":"proposal_writer","status":"open","status_basis":"selected observations","source_issue_ids":["one","two","three"],"criteria":criteria}]}).to_string())]);
        let result = handoff::validate_review_acceptance(
            &pool,
            run.id,
            &corpus.stage_execution_id,
            corpus.generation,
            &outputs,
        )
        .await;
        assert_eq!(
            result.is_ok(),
            accepted,
            "explicit criterion must be contained in the selected issue: {result:?}"
        );
    }
}

#[tokio::test]
async fn review_context_retained_source_unrecoverable_holds_and_never_replaces_corruption() {
    use domain::review_context::{
        EvidenceReference, EvidenceSelector, ReviewCriterion, SourceReference,
    };
    for corrupt_present in [false, true] {
        let (pool, run, _, stage, corpus) = fixture_with_contents(corrupt_present, true).await;
        let original: handoff::InputRef =
            serde_json::from_value(corpus["selected_review_versions"][0].clone()).unwrap();
        let source = SourceReference {
            run_id: run.id,
            name: original.name.clone(),
            producing_generation: original.producing_generation,
            source_sha256: original.source_sha256.clone(),
        };
        let proposal = workflow_outputs::read_at(
            &pool,
            run.id,
            "proposal_current",
            workflow_outputs::current_generation(&pool, run.id)
                .await
                .unwrap(),
        )
        .await
        .unwrap()
        .unwrap();
        let owners = vec!["reviewer".to_owned()];
        let assignment = handoff::ReviewScopeAssignment {
            schema_version: "review_scope_assignment_v1".into(),
            policy_id: "selected_reviewers_all_required".into(),
            run_id: run.id,
            review_pass_id: stage.id.to_string(),
            source_review_pass_ids: vec![corpus["review_pass_id"].as_str().unwrap().into()],
            source_review_pass_id: Some(corpus["review_pass_id"].as_str().unwrap().into()),
            reviewed_proposal: SourceReference {
                run_id: run.id,
                name: proposal.name,
                producing_generation: proposal.generation,
                source_sha256: proposal.sha256,
            },
            selected_agent_ids: owners.clone(),
            items: vec![handoff::AssignedReviewItem {
                source_review_pass_id: corpus["review_pass_id"].as_str().unwrap().into(),
                item_id: "retained-item".into(),
                item_revision: 1,
                previous_item_revision: None,
                obligation: None,
                required_criterion_ids: vec!["criterion".into()],
                assigned_agent_ids: owners,
                criteria: vec![ReviewCriterion {
                    criterion_id: "criterion".into(),
                    required: true,
                    sources: vec![EvidenceReference {
                        source,
                        selector: EvidenceSelector::JsonPointer {
                            pointer: "/issues/0".into(),
                        },
                    }],
                    source_issue_ids: vec![],
                }],
            }],
        };
        let substituted_sha = corpus["selected_review_versions"][1]["source_sha256"]
            .as_str()
            .unwrap();
        if corrupt_present {
            sqlx::query("UPDATE workflow_output_versions SET sha256=$1 WHERE run_id=$2 AND name=$3 AND generation=$4")
                .bind(substituted_sha).bind(run.id.to_string()).bind(&original.name).bind(original.producing_generation)
                .execute(&pool).await.unwrap();
        } else {
            sqlx::query(
                "DELETE FROM workflow_output_versions WHERE run_id=$1 AND name=$2 AND generation=$3",
            )
            .bind(run.id.to_string())
            .bind(&original.name)
            .bind(original.producing_generation)
            .execute(&pool)
            .await
            .unwrap();
        }
        assert!(handoff::ensure_assignment_sources(&pool, &assignment)
            .await
            .is_err());
        let actual:Option<String>=sqlx::query_scalar("SELECT sha256 FROM workflow_output_versions WHERE run_id=$1 AND name=$2 AND generation=$3")
            .bind(run.id.to_string()).bind(&original.name).bind(original.producing_generation).fetch_optional(&pool).await.unwrap();
        assert_eq!(actual, corrupt_present.then(|| substituted_sha.to_owned()));
        let admission: (i64, String) =
            sqlx::query_as("SELECT enabled,reason FROM review_context_admission WHERE singleton=1")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(admission, (0, "selection_manifest_mismatch".into()));
        let stage = stages::find_by_id(&pool, stage.id).await.unwrap().unwrap();
        let packet: Value =
            serde_json::from_str(stage.validation_failure_json.as_deref().unwrap()).unwrap();
        assert_eq!(packet["review_package_status"], "held");
        assert_eq!(
            packet["review_package_reason_code"],
            "selection_manifest_mismatch"
        );
    }
}

#[tokio::test]
async fn review_context_ordinary_enqueue_pins_all_seven_inputs_and_no_stale_split() {
    let (pool, run, plan, stage, _) = fixture().await;
    publish(&pool,run.id,stage.id,"old-split",BTreeMap::from([("proposal_decomposition_plan".into(),json!({"requires_split":true,"split_candidates":[{"candidate_id":"stale","reason":"Old reason"}]}).to_string())])).await;
    let orchestrator = Orchestrator::new(
        pool.clone(),
        crate::event_bus::new_bus(8),
        WorkQueue::new(pool.clone()),
    );
    let task = &plan.states["state_5_proposal_refined"].tasks[0];
    orchestrator
        .enqueue_invoke_agent(run.id, &stage, task, "Writer", 0, 1, &plan, &run, None)
        .await
        .unwrap();
    let items = work_items::list_by_run(&pool, run.id).await.unwrap();
    let payload: Value = serde_json::from_str(&items[0].payload_json).unwrap();
    let manifest: handoff::WriterHandoff =
        serde_json::from_value(payload["p113_review_context"].clone()).unwrap();
    assert_eq!(manifest.inputs.len(), 7);
    assert!(manifest.transition.is_none());
    assert!(!payload["task_inputs"]
        .as_array()
        .unwrap()
        .iter()
        .any(|name| name == "proposal_decomposition_plan"));
    let inputs = handoff::verified_inputs(&pool, run.id, &manifest)
        .await
        .unwrap();
    assert_eq!(inputs.len(), 7);
    let backlog = inputs
        .iter()
        .find(|i| i.name == "score_lift_backlog")
        .unwrap();
    let backlog: Value = serde_json::from_str(&backlog.content).unwrap();
    assert_eq!(
        backlog["items"][0]["source_issue_ids"],
        json!(["one", "two", "three"])
    );
    let readback = db::repos::review_context::readback_json(&pool, run.id)
        .await
        .unwrap();
    let delivery = &readback["delivery"];
    assert_eq!(delivery["review_package_status"], "complete");
    assert!(delivery["review_package_duration_ms"].as_u64().is_some());
    assert!(delivery["review_package_dispatch_duration_ms"]
        .as_u64()
        .is_some());
    assert_eq!(delivery["review_package_dispatch_checks"], 1);
    assert_eq!(delivery["review_package_attempt_count"], 1);
    assert_eq!(delivery["sources"].as_array().unwrap().len(), 7);
}

#[tokio::test]
async fn review_context_missing_run_state_holds_before_any_enqueue() {
    let (pool, run, plan, stage, _) = fixture().await;
    sqlx::query("DELETE FROM workflow_output_versions WHERE run_id=$1 AND name='run_state'")
        .bind(run.id.to_string())
        .execute(&pool)
        .await
        .unwrap();
    let orchestrator = Orchestrator::new(
        pool.clone(),
        crate::event_bus::new_bus(8),
        WorkQueue::new(pool.clone()),
    );
    let task = &plan.states["state_5_proposal_refined"].tasks[0];
    orchestrator
        .enqueue_invoke_agent(run.id, &stage, task, "Writer", 0, 1, &plan, &run, None)
        .await
        .unwrap();
    assert!(work_items::list_by_run(&pool, run.id)
        .await
        .unwrap()
        .is_empty());
    let held = stages::find_by_id(&pool, stage.id).await.unwrap().unwrap();
    assert_eq!(held.status, StageStatus::Blocked);
    let packet: Value = serde_json::from_str(&held.validation_failure_json.unwrap()).unwrap();
    assert!(packet["error"].as_str().unwrap().contains("run_state"));
    assert!(packet["review_package_duration_ms"].as_u64().is_some());
    assert_eq!(packet["review_package_hold_count"], 1);
    assert_eq!(packet["review_package_attempt_count"], 1);
}

#[tokio::test]
async fn review_context_split_enqueue_and_restart_preserve_candidate_reason() {
    let (pool, run, plan, stage, _) = fixture().await;
    let decomposition = StageExecutionId::new();
    let source_state = "state_5a_proposal_decomposition_reviewed";
    sqlx::query("INSERT INTO stage_executions(id,run_id,stage_id,label,status,started_at) VALUES($1,$2,$3,$4,'running',$5)")
        .bind(decomposition.to_string()).bind(run.id.to_string()).bind(source_state).bind(source_state).bind(Utc::now().to_rfc3339()).execute(&pool).await.unwrap();
    publish(&pool,run.id,decomposition,"split",BTreeMap::from([("proposal_decomposition_plan".into(),json!({"requires_split":true,"split_candidates":[{"candidate_id":"split-1","reason":"Reason exists only in the eighth input"}]}).to_string())])).await;
    handoff::pin_writer_transition(
        &pool,
        run.id,
        source_state,
        &stage.stage_id,
        &format!("{source_state}__to__{}__0", stage.stage_id),
        &plan,
    )
    .await
    .unwrap();
    workflow_conflicts::upsert_transition_cursor(
        &pool,
        &WorkflowTransitionCursorRecord {
            schema_version: WorkflowTransitionCursorRecord::SCHEMA_VERSION.into(),
            run_id: run.id.to_string(),
            current_state_id: source_state.into(),
            cursor_status: "graph_transition_selected".into(),
            resume_policy: "continue_from_selected_transition".into(),
            selected_transition_id: Some(format!("{source_state}__to__{}__0", stage.stage_id)),
            selected_next_state_id: Some(stage.stage_id.clone()),
            conflict_id: None,
            conflict_fingerprint: None,
            candidate_transition_hash: Some("accepted-selection".into()),
            terminal_failure_reason: None,
            updated_at: Utc::now(),
        },
    )
    .await
    .unwrap();
    let orchestrator = Orchestrator::new(
        pool.clone(),
        crate::event_bus::new_bus(8),
        WorkQueue::new(pool.clone()),
    );
    let task = &plan.states["state_5_proposal_refined"].tasks[0];
    orchestrator
        .enqueue_invoke_agent(run.id, &stage, task, "Writer", 0, 1, &plan, &run, None)
        .await
        .unwrap();
    drop(orchestrator);
    let items = work_items::list_by_run(&pool, run.id).await.unwrap();
    let payload: Value = serde_json::from_str(&items[0].payload_json).unwrap();
    let manifest: handoff::WriterHandoff =
        serde_json::from_value(payload["p113_review_context"].clone()).unwrap();
    assert_eq!(manifest.inputs.len(), 8);
    let pinned = manifest.transition.as_ref().unwrap().input.clone();
    publish(
        &pool,
        run.id,
        stage.id,
        "later-split",
        BTreeMap::from([(
            "unrelated_sibling".into(),
            json!({"requires_split":false}).to_string(),
        )]),
    )
    .await;
    let inputs = handoff::verified_inputs(&pool, run.id, &manifest)
        .await
        .unwrap();
    let split = inputs
        .iter()
        .find(|i| i.name == "proposal_decomposition_plan")
        .unwrap();
    assert_eq!(split.generation, pinned.producing_generation);
    assert!(split
        .content
        .contains("Reason exists only in the eighth input"));
    assert!(!split.content.contains("stale"));
}

#[tokio::test]
async fn review_context_omitted_merged_source_and_old_manifest_are_rejected() {
    let (pool, run, _plan, stage, _) = fixture().await;
    let head = workflow_outputs::current_generation(&pool, run.id)
        .await
        .unwrap();
    let summary = workflow_outputs::read_at(&pool, run.id, "proposal_review_summary", head)
        .await
        .unwrap()
        .unwrap();
    let backlog = workflow_outputs::read_at(&pool, run.id, "score_lift_backlog", head)
        .await
        .unwrap()
        .unwrap();
    let mut body: Value = serde_json::from_str(&backlog.content).unwrap();
    body["items"][0]["source_issue_ids"] = json!(["one", "two"]);
    let mut outputs = BTreeMap::from([
        ("proposal_review_summary".into(), summary.content),
        ("score_lift_backlog".into(), body.to_string()),
    ]);
    let error = handoff::validate_review_acceptance(
        &pool,
        run.id,
        &summary.stage_execution_id,
        head,
        &outputs,
    )
    .await
    .unwrap_err();
    assert!(error.to_string().contains("omitted"));
    outputs.insert(handoff::CORPUS.into(), "{}".into());
    let error =
        handoff::validate_review_acceptance(&pool, run.id, &stage.id.to_string(), head, &outputs)
            .await
            .unwrap_err();
    assert!(error.to_string().contains("system review corpus"));
}

#[tokio::test]
async fn review_context_obligation_acceptance_rejects_incomplete_state() {
    let (pool, run, _, _, _) = fixture().await;
    let summary = crate::workflow_records::latest(&pool,run.id,"proposal_review_summary").await.unwrap().unwrap();
    let backlog = crate::workflow_records::latest(&pool,run.id,"score_lift_backlog").await.unwrap().unwrap();
    let mut body:Value=serde_json::from_str(&backlog.content).unwrap();
    let valid = json!({"id":"merged","source_issue_ids":["one","two","three"],"required":false,
        "owner_class":"external_prerequisite_owner","status":"external_hold","status_basis":"Upstream gate still pending",
        "resume_when":"The release reviewer publishes the signed gate receipt"});
    for (field, invalid) in [("required",Value::Null),("required",json!("false")),("owner_class",json!(" ")),
        ("status",json!("")),("status_basis",json!("  ")),("resume_when",Value::Null),("resume_when",json!("  "))] {
        body["items"][0]=valid.clone();
        if invalid.is_null() {
            body["items"][0].as_object_mut().unwrap().remove(field);
        } else {
            body["items"][0][field]=invalid;
        }
        let outputs=BTreeMap::from([("proposal_review_summary".into(),summary.content.clone()),("score_lift_backlog".into(),body.to_string())]);
        let error=handoff::validate_review_acceptance(&pool,run.id,&summary.stage_execution_id,summary.generation,&outputs).await
            .expect_err(&format!("v1 obligation must validate {field}"));
        assert!(format!("{error:#}").contains(field),"{error:#}");
    }
    body["items"][0]=valid;
    let outputs=BTreeMap::from([("proposal_review_summary".into(),summary.content.clone()),("score_lift_backlog".into(),body.to_string())]);
    handoff::validate_review_acceptance(&pool,run.id,&summary.stage_execution_id,summary.generation,&outputs).await.unwrap();
    assert_eq!(crate::workflow_records::latest(&pool,run.id,"score_lift_backlog").await.unwrap().unwrap().content,backlog.content);
}

#[tokio::test]
async fn review_context_obligation_rejects_ambiguous_source_in_preexisting_system_manifest() {
    let (pool, run, _, _, mut manifest)=fixture().await;
    let earlier=crate::workflow_records::latest(&pool,run.id,"score_lift_backlog").await.unwrap().unwrap();
    let stage:StageExecutionId=earlier.stage_execution_id.parse().unwrap();
    let duplicate=json!({"issues":[{"issue_id":"P113-DUP-001","text":"first obligation"},{"issue_id":"P113-DUP-001","text":"different obligation"}]});
    let gen=publish(&pool,run.id,stage,"two-definitions",BTreeMap::from([("source-1".into(),duplicate.to_string())])).await;
    let record=workflow_outputs::read_at(&pool,run.id,"source-1",gen).await.unwrap().unwrap();
    let source=handoff::InputRef::from(&record);
    manifest["selected_review_versions"]=json!([source]);
    // A previous engine used only the last definition when composing this inventory.
    manifest["source_issues"]=json!([{"issue_id":"P113-DUP-001","source":source,"selector":{"type":"json_pointer","pointer":"/issues/1"}}]);
    let gen=publish(&pool,run.id,stage,"old-collapsed-inventory",BTreeMap::from([(handoff::CORPUS.into(),manifest.to_string())])).await;
    let corpus=workflow_outputs::read_at(&pool,run.id,handoff::CORPUS,gen).await.unwrap().unwrap();
    let reference=handoff::corpus_ref(&corpus,&manifest);
    let summary=json!({"review_pass_id":stage,"review_corpus_ref":reference});
    let backlog=json!({"review_pass_id":stage,"review_corpus_ref":reference,"items":[{"id":"one","source_issue_ids":["P113-DUP-001"],
        "required":true,"owner_class":"proposal_writer","status":"open","status_basis":"Reviewed source identifies a defect"}]});
    let outputs=BTreeMap::from([("proposal_review_summary".into(),summary.to_string()),("score_lift_backlog".into(),backlog.to_string())]);
    let error=handoff::validate_review_acceptance(&pool,run.id,&earlier.stage_execution_id,gen,&outputs).await.expect_err("two issue definitions must fail closed");
    assert!(format!("{error:#}").contains("ambiguous"),"{error:#}");
    assert_eq!(crate::workflow_records::latest(&pool,run.id,"score_lift_backlog").await.unwrap().unwrap().content,earlier.content);
}

fn normative(case: &str) -> Value {
    let value: Value = serde_json::from_str(include_str!(
        "../../../../../../docs/evidence/rollout-contract/review-context/failure-cases.fixture.json"
    ))
    .unwrap();
    value["cases"]
        .as_array()
        .unwrap()
        .iter()
        .find(|value| value["case_id"] == case)
        .unwrap()
        .clone()
}

#[tokio::test]
async fn review_context_normative_source_loss_and_reconstruction_use_pinned_manifest() {
    for case_id in ["manifest-source-loss", "manifest-source-reconstruction"] {
        let case = normative(case_id);
        let retain = case["input"]["pinned_source_reconstruction_available"]
            .as_bool()
            .unwrap();
        let (pool, run, plan, stage, corpus) = fixture_with_contents(retain, true).await;
        let expected = case["expected"].clone();
        let selected: Vec<_> = corpus["selected_review_versions"]
            .as_array()
            .unwrap()
            .iter()
            .map(|value| value["name"].clone())
            .collect();
        assert_eq!(json!(selected), case["input"]["selected_sources"]);
        sqlx::query("DELETE FROM workflow_output_versions WHERE run_id=$1 AND name='source-2'")
            .bind(run.id.to_string())
            .execute(&pool)
            .await
            .unwrap();
        let orchestrator = Orchestrator::new(
            pool.clone(),
            crate::event_bus::new_bus(8),
            WorkQueue::new(pool.clone()),
        );
        let task = &plan.states["state_5_proposal_refined"].tasks[0];
        orchestrator
            .enqueue_invoke_agent(run.id, &stage, task, "Writer", 0, 1, &plan, &run, None)
            .await
            .unwrap();
        drop(orchestrator);
        let items = work_items::list_by_run(&pool, run.id).await.unwrap();
        assert_eq!(
            !items.is_empty(),
            expected["writer_dispatched"].as_bool().unwrap()
        );
        let readback = stages::find_by_id(&pool, stage.id).await.unwrap().unwrap();
        let diagnostic: Value =
            serde_json::from_str(&readback.validation_failure_json.unwrap()).unwrap();
        assert_eq!(
            diagnostic["review_package_status"],
            expected["review_package_status"]
        );
        assert!(diagnostic["accepted_review_generation"].as_i64().is_some());
        assert_eq!(
            diagnostic["frozen_mode_preserved"],
            expected["frozen_mode_preserved"]
        );
        if retain {
            let payload: Value = serde_json::from_str(&items[0].payload_json).unwrap();
            let manifest: handoff::WriterHandoff =
                serde_json::from_value(payload["p113_review_context"].clone()).unwrap();
            assert_eq!(manifest.reconstructed_sources.len(), 1);
            let inputs = handoff::verified_inputs(&pool, run.id, &manifest)
                .await
                .unwrap();
            let body: Value = serde_json::from_str(
                &inputs
                    .iter()
                    .find(|value| value.name == handoff::CORPUS)
                    .unwrap()
                    .content,
            )
            .unwrap();
            let actual: Vec<_> = body["selected_review_versions"]
                .as_array()
                .unwrap()
                .iter()
                .map(|v| v["name"].clone())
                .collect();
            assert_eq!(json!(actual), expected["delivered_sources"]);
            for source in body["selected_review_versions"].as_array().unwrap() {
                assert_eq!(
                    db::evidence_spool::sha256_hex(source["content"].as_str().unwrap().as_bytes()),
                    source["source_sha256"]
                );
            }
        } else {
            assert_eq!(
                diagnostic["review_package_reason_code"],
                expected["review_package_reason_code"]
            );
            assert_eq!(readback.status, StageStatus::Blocked);
        }
        let generation = workflow_outputs::current_generation(&pool, run.id)
            .await
            .unwrap();
        assert!(
            workflow_outputs::read_at(&pool, run.id, "score_lift_backlog", generation)
                .await
                .unwrap()
                .is_some()
        );
    }
}

#[tokio::test]
async fn review_context_normative_missing_branch_input_holds_with_passing_scores() {
    let case = normative("missing-branch-input");
    let (pool, run, plan, stage, _) = fixture_with_contents(true, false).await;
    let source = "state_5a_proposal_decomposition_reviewed";
    let source_id = StageExecutionId::new();
    sqlx::query("INSERT INTO stage_executions(id,run_id,stage_id,label,status,started_at) VALUES($1,$2,$3,$4,'running',$5)")
        .bind(source_id.to_string()).bind(run.id.to_string()).bind(source).bind(source).bind(Utc::now().to_rfc3339()).execute(&pool).await.unwrap();
    publish(&pool,run.id,source_id,"accepted-required-split",BTreeMap::from([("proposal_decomposition_plan".into(),json!({"requires_split":true,"split_candidates":[{"candidate_id":"required","reason":"Required branch reason"}]}).to_string())])).await;
    handoff::pin_writer_transition(
        &pool,
        run.id,
        source,
        &stage.stage_id,
        &format!("{source}__to__{}__0", stage.stage_id),
        &plan,
    )
    .await
    .unwrap();
    sqlx::query("DELETE FROM workflow_output_versions WHERE run_id=$1 AND name='proposal_decomposition_plan'").bind(run.id.to_string()).execute(&pool).await.unwrap();
    workflow_conflicts::upsert_transition_cursor(
        &pool,
        &WorkflowTransitionCursorRecord {
            schema_version: WorkflowTransitionCursorRecord::SCHEMA_VERSION.into(),
            run_id: run.id.to_string(),
            current_state_id: source.into(),
            cursor_status: "graph_transition_selected".into(),
            resume_policy: "continue_from_selected_transition".into(),
            selected_transition_id: Some(format!("{source}__to__{}__0", stage.stage_id)),
            selected_next_state_id: Some(stage.stage_id.clone()),
            conflict_id: None,
            conflict_fingerprint: None,
            candidate_transition_hash: Some("accepted-selection".into()),
            terminal_failure_reason: None,
            updated_at: Utc::now(),
        },
    )
    .await
    .unwrap();
    let orchestrator = Orchestrator::new(
        pool.clone(),
        crate::event_bus::new_bus(8),
        WorkQueue::new(pool.clone()),
    );
    orchestrator
        .enqueue_invoke_agent(
            run.id,
            &stage,
            &plan.states["state_5_proposal_refined"].tasks[0],
            "Writer",
            0,
            1,
            &plan,
            &run,
            None,
        )
        .await
        .unwrap();
    assert_eq!(
        !work_items::list_by_run(&pool, run.id)
            .await
            .unwrap()
            .is_empty(),
        case["expected"]["writer_dispatched"].as_bool().unwrap()
    );
    let readback = stages::find_by_id(&pool, stage.id).await.unwrap().unwrap();
    let diagnostic: Value =
        serde_json::from_str(&readback.validation_failure_json.unwrap()).unwrap();
    for field in [
        "review_package_status",
        "review_package_reason_code",
        "backend_decision",
    ] {
        assert_eq!(diagnostic[field], case["expected"][field]);
    }
}

#[tokio::test]
async fn review_context_same_name_change_after_enqueue_stops_resume() {
    let (pool, run, plan, stage, _) = fixture().await;
    let task = &plan.states["state_5_proposal_refined"].tasks[0];
    let manifest = handoff::prepare_writer_handoff(&pool, run.id, &stage, &plan, task)
        .await
        .unwrap()
        .unwrap();
    publish(
        &pool,
        run.id,
        stage.id,
        "changed-backlog",
        BTreeMap::from([(
            "score_lift_backlog".into(),
            json!({"review_pass_id":"other","items":[]}).to_string(),
        )]),
    )
    .await;
    let error = handoff::verified_inputs(&pool, run.id, &manifest)
        .await
        .unwrap_err();
    assert!(error.to_string().contains("changed since enqueue"));
}

#[tokio::test]
async fn review_context_enqueue_frontier_survives_claim_and_unrelated_publications() {
    let (pool, run, plan, stage, _) = fixture().await;
    let orchestrator = Orchestrator::new(
        pool.clone(),
        crate::event_bus::new_bus(8),
        WorkQueue::new(pool.clone()),
    );
    let task = &plan.states["state_5_proposal_refined"].tasks[0];
    orchestrator
        .enqueue_invoke_agent(run.id, &stage, task, "Writer", 0, 1, &plan, &run, None)
        .await
        .unwrap();
    let item = work_items::list_by_run(&pool, run.id)
        .await
        .unwrap()
        .remove(0);
    let payload: Value = serde_json::from_str(&item.payload_json).unwrap();
    let frontier = payload["p113_input_generation"].as_i64().unwrap();
    publish(
        &pool,
        run.id,
        stage.id,
        "sibling",
        BTreeMap::from([("sibling".into(), "New independent bytes".into())]),
    )
    .await;
    let execution = AgentExecutionId::new();
    sqlx::query("INSERT INTO agent_executions(id,stage_execution_id,agent_id,provider,status,started_at) VALUES($1,$2,'proposal_writer','fixture','running',$3)")
        .bind(execution.to_string()).bind(stage.id.to_string()).bind(Utc::now().to_rfc3339()).execute(&pool).await.unwrap();
    sqlx::query("UPDATE work_items SET status='running',payload_json=(payload_json::jsonb||jsonb_build_object('p058_claimed',coalesce(payload_json::jsonb->'p058_claimed','{}'::jsonb)||jsonb_build_object('agent_execution_id',$1::text)))::text WHERE id=$2")
        .bind(execution.to_string()).bind(&item.id).execute(&pool).await.unwrap();
    let actual = crate::workflow_records::pin(&pool, run.id, &item.id, execution)
        .await
        .unwrap();
    assert_eq!(actual, frontier);
    assert_eq!(
        crate::workflow_records::pin(&pool, run.id, &item.id, execution)
            .await
            .unwrap(),
        frontier
    );
    let manifest: handoff::WriterHandoff =
        serde_json::from_value(payload["p113_review_context"].clone()).unwrap();
    assert_eq!(
        handoff::verified_inputs(&pool, run.id, &manifest)
            .await
            .unwrap()
            .len(),
        7
    );
}

#[tokio::test]
async fn review_context_lost_cursor_blocks_both_frozen_transports() {
    for versioned in [false, true] {
        let (pool, run, mut plan, stage, _) = fixture().await;
        plan.versioned_outputs = versioned;
        sqlx::query("DELETE FROM workflow_transition_cursors WHERE run_id=$1")
            .bind(run.id.to_string())
            .execute(&pool)
            .await
            .unwrap();
        let orchestrator = Orchestrator::new(
            pool.clone(),
            crate::event_bus::new_bus(8),
            WorkQueue::new(pool.clone()),
        );
        orchestrator
            .enqueue_invoke_agent(
                run.id,
                &stage,
                &plan.states["state_5_proposal_refined"].tasks[0],
                "Writer",
                0,
                1,
                &plan,
                &run,
                None,
            )
            .await
            .unwrap();
        assert!(work_items::list_by_run(&pool, run.id)
            .await
            .unwrap()
            .is_empty());
        let held = stages::find_by_id(&pool, stage.id).await.unwrap().unwrap();
        assert_eq!(held.status, StageStatus::Blocked);
        assert!(held
            .validation_failure_json
            .unwrap()
            .contains("cursor missing"));
    }
}

#[tokio::test]
async fn review_context_qualified_source_links_accept_exact_identity_and_reject_old_generation() {
    let (pool, run, _plan, _stage, corpus) = fixture().await;
    let head = workflow_outputs::current_generation(&pool, run.id)
        .await
        .unwrap();
    let summary = workflow_outputs::read_at(&pool, run.id, "proposal_review_summary", head)
        .await
        .unwrap()
        .unwrap();
    let backlog = workflow_outputs::read_at(&pool, run.id, "score_lift_backlog", head)
        .await
        .unwrap()
        .unwrap();
    let mut body: Value = serde_json::from_str(&backlog.content).unwrap();
    let links:Vec<Value>=corpus["source_issues"].as_array().unwrap().iter().map(|issue|json!({"issue_id":issue["issue_id"],"source":{
        "run_id":run.id,"name":issue["source"]["name"],"producing_generation":issue["source"]["producing_generation"],"source_sha256":issue["source"]["source_sha256"]}})).collect();
    body["items"][0]["source_issue_ids"] = json!(links);
    let mut outputs = BTreeMap::from([
        ("proposal_review_summary".into(), summary.content.clone()),
        ("score_lift_backlog".into(), body.to_string()),
    ]);
    handoff::validate_review_acceptance(&pool, run.id, &summary.stage_execution_id, head, &outputs)
        .await
        .unwrap();
    body["items"][0]["source_issue_ids"][0]["source"]["producing_generation"] = json!(head);
    outputs.insert("score_lift_backlog".into(), body.to_string());
    assert!(handoff::validate_review_acceptance(
        &pool,
        run.id,
        &summary.stage_execution_id,
        head,
        &outputs
    )
    .await
    .unwrap_err()
    .to_string()
    .contains("stale source"));
}

#[tokio::test]
async fn review_context_split_same_attempt_substitution_holds_both_transports() {
    for versioned in [false, true] {
        let (pool, run, mut plan, stage, _) = fixture().await;
        plan.versioned_outputs = versioned;
        let source = "state_5a_proposal_decomposition_reviewed";
        let source_id = StageExecutionId::new();
        sqlx::query("INSERT INTO stage_executions(id,run_id,stage_id,label,status,started_at) VALUES($1,$2,$3,$4,'running',$5)")
            .bind(source_id.to_string()).bind(run.id.to_string()).bind(source).bind(source).bind(Utc::now().to_rfc3339()).execute(&pool).await.unwrap();
        publish(&pool,run.id,source_id,"original-split",BTreeMap::from([("proposal_decomposition_plan".into(),json!({"requires_split":true,"split_candidates":[{"candidate_id":"accepted","reason":"Accepted exact reason"}]}).to_string())])).await;
        let selected = format!("{source}__to__{}__0", stage.stage_id);
        handoff::pin_writer_transition(&pool, run.id, source, &stage.stage_id, &selected, &plan)
            .await
            .unwrap();
        workflow_conflicts::upsert_transition_cursor(
            &pool,
            &WorkflowTransitionCursorRecord {
                schema_version: WorkflowTransitionCursorRecord::SCHEMA_VERSION.into(),
                run_id: run.id.to_string(),
                current_state_id: source.into(),
                cursor_status: "graph_transition_selected".into(),
                resume_policy: "continue_from_selected_transition".into(),
                selected_transition_id: Some(selected.clone()),
                selected_next_state_id: Some(stage.stage_id.clone()),
                conflict_id: None,
                conflict_fingerprint: None,
                candidate_transition_hash: Some("accepted-selection".into()),
                terminal_failure_reason: None,
                updated_at: Utc::now(),
            },
        )
        .await
        .unwrap();
        publish(&pool,run.id,source_id,"substituted-split",BTreeMap::from([("proposal_decomposition_plan".into(),json!({"requires_split":true,"split_candidates":[{"candidate_id":"substituted","reason":"Unaccepted changed reason"}]}).to_string())])).await;
        assert!(handoff::pin_writer_transition(
            &pool,
            run.id,
            source,
            &stage.stage_id,
            &selected,
            &plan
        )
        .await
        .is_err());
        let orchestrator = Orchestrator::new(
            pool.clone(),
            crate::event_bus::new_bus(8),
            WorkQueue::new(pool.clone()),
        );
        orchestrator
            .enqueue_invoke_agent(
                run.id,
                &stage,
                &plan.states["state_5_proposal_refined"].tasks[0],
                "Writer",
                0,
                1,
                &plan,
                &run,
                None,
            )
            .await
            .unwrap();
        assert!(work_items::list_by_run(&pool, run.id)
            .await
            .unwrap()
            .is_empty());
        let held = stages::find_by_id(&pool, stage.id).await.unwrap().unwrap();
        assert_eq!(held.status, StageStatus::Blocked);
        assert!(held
            .validation_failure_json
            .unwrap()
            .contains("changed after accepted transition"));
    }
}

#[tokio::test]
async fn p117_unopted_stock_writer_receives_conditional_input_from_exact_transition() {
    let (pool, run, mut plan, stage, _) = fixture().await;
    plan.review_context_contract_version = None;
    plan.versioned_outputs = true;
    let source = "state_5a_proposal_decomposition_reviewed";
    let source_id = StageExecutionId::new();
    sqlx::query("INSERT INTO stage_executions(id,run_id,stage_id,label,status,started_at) VALUES($1,$2,$3,$4,'running',$5)")
            .bind(source_id.to_string()).bind(run.id.to_string()).bind(source).bind(source).bind(Utc::now().to_rfc3339()).execute(&pool).await.unwrap();
    let original = publish(&pool,run.id,source_id,"original-split",BTreeMap::from([("proposal_decomposition_plan".into(),json!({"requires_split":true,"split_candidates":[{"candidate_id":"accepted","reason":"Accepted exact reason"}]}).to_string())])).await;
    let selected = format!("{source}__to__{}__0", stage.stage_id);
    handoff::pin_writer_transition(&pool, run.id, source, &stage.stage_id, &selected, &plan)
        .await
        .unwrap();
    workflow_conflicts::upsert_transition_cursor(
        &pool,
        &WorkflowTransitionCursorRecord {
            schema_version: WorkflowTransitionCursorRecord::SCHEMA_VERSION.into(),
            run_id: run.id.to_string(),
            current_state_id: source.into(),
            cursor_status: "graph_transition_selected".into(),
            resume_policy: "continue_from_selected_transition".into(),
            selected_transition_id: Some(selected.clone()),
            selected_next_state_id: Some(stage.stage_id.clone()),
            conflict_id: None,
            conflict_fingerprint: None,
            candidate_transition_hash: Some("accepted-selection".into()),
            terminal_failure_reason: None,
            updated_at: Utc::now(),
        },
    )
    .await
    .unwrap();
    publish(&pool,run.id,source_id,"substituted-split",BTreeMap::from([("proposal_decomposition_plan".into(),json!({"requires_split":true,"split_candidates":[{"candidate_id":"substituted","reason":"Unaccepted changed reason"}]}).to_string())])).await;

    let orchestrator = Orchestrator::new(
        pool.clone(),
        crate::event_bus::new_bus(8),
        WorkQueue::new(pool.clone()),
    );
    orchestrator
        .enqueue_invoke_agent(
            run.id,
            &stage,
            &plan.states[&stage.stage_id].tasks[0],
            "Writer",
            0,
            1,
            &plan,
            &run,
            None,
        )
        .await
        .unwrap();
    let items = work_items::list_by_run(&pool, run.id).await.unwrap();
    assert_eq!(items.len(), 1);
    let item = &items[0];
    let payload: Value = serde_json::from_str(&item.payload_json).unwrap();
    assert_eq!(payload["p117_branch_frontier"], original);
    assert_eq!(
        payload["p117_branch_input"]["stage_execution_id"],
        source_id.to_string()
    );
    assert!(payload["task_inputs"]
        .as_array()
        .unwrap()
        .contains(&json!("proposal_decomposition_plan")));
    let execution = AgentExecutionId::new();
    let role = payload["agent_id"].as_str().unwrap();
    let mut claimed = payload.clone();
    claimed["p058_claimed"] = json!({"agent_execution_id": execution});
    let now = Utc::now().to_rfc3339();
    sqlx::query("INSERT INTO agent_executions(id,stage_execution_id,owner_id,agent_id,provider,status,started_at)
        VALUES ($1,$2,$2,$3,'fixture','running',$4)")
        .bind(execution.to_string()).bind(stage.id.to_string()).bind(role).bind(&now)
        .execute(&pool).await.unwrap();
    sqlx::query("UPDATE work_items SET status='running',attempt_count=1,payload_json=$2 WHERE id=$1")
        .bind(&item.id).bind(claimed.to_string()).execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO artifact_source_generation_claims
        (run_id,owner_id,stage_execution_id,agent_execution_id,source_work_item_id,created_at,updated_at)
        VALUES($1,$2,$2,$3,$4,$5,$5)")
        .bind(run.id.to_string()).bind(stage.id.to_string()).bind(execution.to_string())
        .bind(&item.id).bind(&now).execute(&pool).await.unwrap();
    let generation = crate::workflow_records::pin(&pool, run.id, &item.id, execution)
        .await
        .unwrap();
    let record =
        workflow_outputs::read_at(&pool, run.id, "proposal_decomposition_plan", generation)
            .await
            .unwrap()
            .unwrap();
    assert_eq!(record.generation, original);
    assert!(record.content.contains("Accepted exact reason"));
}
