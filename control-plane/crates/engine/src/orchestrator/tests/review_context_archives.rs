//! Original-byte historical replay. Legacy ambiguity is retained as a hold,
//! never converted into invented reviewer identities or verified decisions.
use super::*;
use crate::review_context_handoff as handoff;
use db::repos::workflow_outputs::{self, CommitOutputs};
use serde_json::{json, Value};
use std::collections::BTreeMap;

async fn publish_archive(
    pool: &sqlx::SqlitePool,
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

// The archive's original acceptance predates the v1 source-inventory gate.
// Run its independent frozen-route check even when a new v1 enrollment holds.
async fn frozen_archive_behavior(
    pool: &sqlx::SqlitePool,
    run: &domain::run::Run,
    plan: &workflow::plan::RunPlan,
    case: &Value,
    originals: &BTreeMap<String, String>,
    issues: &[Value],
) -> Value {
    let dir = tempfile::tempdir().unwrap();
    let mut run = run.clone();
    run.workspace_root = dir.path().display().to_string();
    run.chainworks_meta_root = Some(dir.path().join(".chainworks").display().to_string());
    let mut frozen = plan.clone();
    frozen.review_context_contract_version = None;
    let case_id = case["case_id"].as_str().unwrap();
    let responses: Value = serde_json::from_str(include_str!(
        "../../../tests/fixtures/review-context-archive-responses.json"
    ))
    .unwrap();
    let record = &responses["cases"][case_id]["coverage"];
    let bytes = record["content"].as_str().unwrap();
    assert_eq!(
        db::evidence_spool::sha256_hex(bytes.as_bytes()),
        record["sha256"]
    );
    let coverage: Value = serde_json::from_str(bytes).unwrap();
    let orchestrator = Orchestrator::new(
        pool.clone(),
        crate::event_bus::new_bus(8),
        WorkQueue::new(pool.clone()),
    );
    let mut projections = Vec::new();
    for versioned in [false, true] {
        frozen.versioned_outputs = versioned;
        for (name, body) in originals {
            if versioned {
                let input = crate::workflow_records::latest(pool, run.id, name)
                    .await
                    .unwrap()
                    .unwrap();
                assert_eq!(&input.content, body);
            } else {
                let path = resolve_path_template(
                    &frozen.artifact_paths[name],
                    &run.workspace_root,
                    run.chainworks_meta_root.as_deref(),
                );
                std::fs::create_dir_all(std::path::Path::new(&path).parent().unwrap()).unwrap();
                std::fs::write(&path, body).unwrap();
                assert_eq!(std::fs::read(&path).unwrap(), body.as_bytes());
            }
        }
        let backlog = orchestrator
            .read_artifact_json("score_lift_backlog", &run, &frozen)
            .await
            .unwrap();
        let summary = orchestrator
            .read_artifact_json("proposal_review_summary", &run, &frozen)
            .await
            .unwrap();
        assert_eq!(backlog["review_pass_id"], case["review_pass_id"]);
        assert_eq!(
            crate::proposal_refinement::coverage_issues(&backlog, &coverage),
            Vec::<String>::new(),
            "{case_id}"
        );
        let mut routes = Vec::new();
        for state in ["state_4_proposal_reviewed", "state_5_proposal_refined"] {
            let mut selected = Vec::new();
            for (index, t) in frozen.states[state].transitions.iter().enumerate() {
                let evaluated = orchestrator
                    .evaluate_transition_candidate(index, state, t, &run, &frozen)
                    .await;
                if evaluated.result == CandidateTransitionResult::Matched {
                    selected.push(evaluated.to_state_id);
                } else {
                    assert_eq!(
                        evaluated.result,
                        CandidateTransitionResult::NotMatched,
                        "{case_id}: {evaluated:?}"
                    );
                }
            }
            assert_eq!(
                selected,
                [if state == "state_4_proposal_reviewed" {
                    "state_5_proposal_refined"
                } else {
                    "state_4_proposal_reviewed"
                }]
            );
            routes.extend(selected);
        }
        let items = backlog["items"].as_array().unwrap();
        let (count, blockers, average, min) = match case_id {
            "p070-r14" => (7, 2, 9.72, 9.2),
            "p070-r4" => (9, 9, 8.84, 8.0),
            "p106-r5" => (9, 4, 9.06, 7.8),
            "p106-r4" => (11, 4, 8.7, 8.0),
            _ => panic!("unexpected archive case"),
        };
        assert_eq!(items.len(), count);
        assert_eq!(summary["blocker_count"], blockers);
        assert_eq!(summary["average_score"], average);
        assert_eq!(summary["min_individual_score"], min);
        let original: Value = serde_json::from_str(&originals["score_lift_backlog"]).unwrap();
        assert_eq!(items, original["items"].as_array().unwrap());
        if case_id == "p106-r4" {
            let merged = items
                .iter()
                .find(|i| i["id"] == "P106-R4-SL-NB-001")
                .unwrap();
            assert_eq!(
                merged["source_issue_ids"],
                json!([
                    "OBS-P106-R4-N-001",
                    "P106-API-R4-NB-001",
                    "REL-P106-R4-NB-001"
                ])
            );
        }
        if case_id == "p070-r4" {
            let wait = items
                .iter()
                .find(|i| i["id"] == "P070-OBSROLL-R4-003")
                .unwrap();
            assert_eq!(wait["owner_class"], "external_prerequisite_owner");
            assert_eq!(wait["status"], "external_hold");
        }
        let mut edges = BTreeMap::new();
        for item in items {
            let item_id = item["id"].as_str().unwrap();
            let declared = item["source_issue_ids"].as_array();
            let ids = match declared {
                Some(ids) => ids.iter().map(|value| value.as_str().unwrap()).collect(),
                None => vec![item_id],
            };
            let mut sources = Vec::new();
            for id in ids {
                let found: Vec<_> = issues
                    .iter()
                    .filter(|issue| issue["issue_id"] == id)
                    .collect();
                if declared.is_some() {
                    assert_eq!(found.len(), 1, "{case_id}: lost declared source {id}");
                }
                if let [source] = found.as_slice() {
                    let archived = case["selected_reviews"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .find(|r| r["name"] == source["source"]["name"])
                        .unwrap();
                    let raw: Value =
                        serde_json::from_str(archived["content"].as_str().unwrap()).unwrap();
                    assert!(raw
                        .pointer(source["selector"]["pointer"].as_str().unwrap())
                        .unwrap()
                        .to_string()
                        .contains(id));
                    sources.push(json!({"issue_id":id,"original_review":archived["name"],"original_sha256":archived["sha256"],"selector":source["selector"]}));
                }
            }
            edges.insert(item_id,json!({"origin":if sources.is_empty() {"unknown"} else {"identified"},"sources":sources}));
        }
        let unknown = edges
            .values()
            .filter(|edge| edge["origin"] == "unknown")
            .count();
        match case_id {
            "p070-r14" => assert!(unknown > 0),
            "p106-r5" => {
                assert_eq!(unknown, 1);
                assert_eq!(edges["APPLE-P106-R5-ADV-001"]["origin"], "unknown");
            }
            _ => assert_eq!(unknown, 0),
        }
        projections.push(json!({"case_id":case_id,"original_review_pass_id":case["review_pass_id"],"items":items,"original_source_edges":edges,
            "coverage_member":record["member"],"coverage_sha256":record["sha256"],"author_coverage":coverage,"next_states":routes,"blocker_count":blockers,"average_score":average,"minimum_score":min}));
    }
    assert_eq!(projections[0], projections[1]);
    projections.pop().unwrap()
}

#[tokio::test]
async fn review_context_four_original_archives_keep_all_seven_inputs_and_source_edges() {
    let archive: Value = serde_json::from_str(include_str!(
        "../../../tests/fixtures/review-context-archives.json"
    ))
    .unwrap();
    let mut verified_hashes = 0;
    let mut measurements = Vec::new();
    let mut packages = Vec::new();
    let mut frozen_behavior = Vec::new();
    for case in archive["cases"].as_array().unwrap() {
        let pool = test_pool().await;
        let run = test_run(RunId::new());
        ideas::insert(&pool, &test_idea(run.idea_id)).await.unwrap();
        runs::insert(&pool, &run).await.unwrap();
        let source = StageExecutionId::new();
        let writer = StageExecutionId::new();
        for (id, state) in [
            (source, "state_4_proposal_reviewed"),
            (writer, "state_5_proposal_refined"),
        ] {
            sqlx::query("INSERT INTO stage_executions(id,run_id,stage_id,label,status,started_at) VALUES(?,?,?,?,'running',?)")
                .bind(id.to_string()).bind(run.id.to_string()).bind(state).bind(state).bind(Utc::now().to_rfc3339()).execute(&pool).await.unwrap();
        }
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
        let dir = tempfile::tempdir().unwrap();
        let workflow = dir.path().join("workflow.yaml");
        std::fs::write(
            &workflow,
            std::fs::read_to_string(root.join("examples/workflows/full-mvp-live.yaml"))
                .unwrap()
                .replacen(
                    "workflow:\n",
                    "workflow:\n  review_context_contract_version: v1\n",
                    1,
                ),
        )
        .unwrap();
        let mut plan = workflow::compiler::compile(
            workflow.to_str().unwrap(),
            root.join("examples/agents/agents.yaml").to_str().unwrap(),
        )
        .unwrap();
        plan.mission_context_version = None;
        let mut originals = BTreeMap::new();
        for (name, input) in case["inputs"].as_object().unwrap() {
            let content = input["content"].as_str().unwrap();
            assert_eq!(
                db::evidence_spool::sha256_hex(content.as_bytes()),
                input["sha256"].as_str().unwrap()
            );
            verified_hashes += 1;
            originals.insert(name.clone(), content.to_owned());
        }
        assert_eq!(originals.len(), 7);
        let original_generation =
            publish_archive(&pool, run.id, source, "archive-inputs", originals.clone()).await;
        let names = originals.keys().cloned().collect::<Vec<_>>();
        // Both frozen transports start from the exact seven original values,
        // including run_state, which the older six-input replay omitted.
        for versioned in [false, true] {
            plan.versioned_outputs = versioned;
            let records = crate::workflow_records::inputs(
                &pool,
                run.id,
                original_generation,
                &names,
                "refine_proposal",
            )
            .await
            .unwrap();
            assert_eq!(records.len(), 7);
            for record in records {
                assert_eq!(record.content, originals[&record.name]);
                assert_eq!(record.sha256, case["inputs"][&record.name]["sha256"]);
            }
        }
        let reviews = case["selected_reviews"].as_array().unwrap();
        let mut selected = BTreeMap::new();
        for review in reviews {
            let content = review["content"].as_str().unwrap();
            assert_eq!(
                db::evidence_spool::sha256_hex(content.as_bytes()),
                review["sha256"].as_str().unwrap()
            );
            verified_hashes += 1;
            selected.insert(
                review["name"].as_str().unwrap().to_owned(),
                content.to_owned(),
            );
        }
        let generation =
            publish_archive(&pool, run.id, source, "archive-reviewers", selected).await;
        let proposal = workflow_outputs::read_at(&pool, run.id, "proposal_current", generation)
            .await
            .unwrap()
            .unwrap();
        let mut source_refs = Vec::new();
        let mut issues = Vec::new();
        for review in reviews {
            let record = workflow_outputs::read_at(
                &pool,
                run.id,
                review["name"].as_str().unwrap(),
                generation,
            )
            .await
            .unwrap()
            .unwrap();
            let reference = handoff::InputRef::from(&record);
            issues.extend(handoff::source_issues(
                &reference,
                &serde_json::from_str::<Value>(&record.content).unwrap(),
            ).unwrap());
            let mut retained = serde_json::to_value(reference).unwrap();
            retained["content"] = json!(record.content);
            source_refs.push(retained);
        }
        frozen_behavior
            .push(frozen_archive_behavior(&pool, &run, &plan, case, &originals, &issues).await);
        let manifest = json!({"review_context_contract_version":"v1","run_id":run.id,"review_pass_id":source,"stage_execution_id":source,
            "attempt_number":1,"reviewed_proposal":handoff::InputRef::from(&proposal),"selected_review_versions":source_refs,"source_issues":issues});
        let generation = publish_archive(
            &pool,
            run.id,
            source,
            "system-manifest",
            BTreeMap::from([(handoff::CORPUS.into(), manifest.to_string())]),
        )
        .await;
        let corpus = workflow_outputs::read_at(&pool, run.id, handoff::CORPUS, generation)
            .await
            .unwrap()
            .unwrap();
        let reference = handoff::corpus_ref(&corpus, &manifest);
        let mut summary: Value =
            serde_json::from_str(&originals["proposal_review_summary"]).unwrap();
        let mut backlog: Value = serde_json::from_str(&originals["score_lift_backlog"]).unwrap();
        let original_items = backlog["items"].clone();
        for value in [&mut summary, &mut backlog] {
            value["review_pass_id"] = json!(source);
            value["review_corpus_ref"] = reference.clone();
        }
        let historical = handoff::normalize_historical_backlog(&manifest, &mut backlog);
        if case["case_id"] == "p070-r14" {
            assert!(historical.is_err());
        } else {
            historical.unwrap();
            for (original, normalized) in original_items
                .as_array()
                .unwrap()
                .iter()
                .zip(backlog["items"].as_array().unwrap())
            {
                for (field, value) in original.as_object().unwrap() {
                    assert_eq!(
                        &normalized[field], value,
                        "historical role/status/source loss"
                    );
                }
            }
        }
        if case["case_id"] == "p106-r4" {
            // The archive explicitly classified every role via priority, and
            // supplied an owner. There is no historical item status to infer.
            for item in backlog["items"].as_array_mut().unwrap() {
                item["required"] = match item["priority"].as_str().unwrap() {
                    "blocking" => json!(true),
                    "advisory" => json!(false),
                    priority => panic!("unknown historical role: {priority}"),
                };
                assert!(item.get("status").is_none());
                item["status"] = json!("unknown");
                item["status_basis"] = json!("Accepted historical backlog omitted item status");
                item["historical_role_source"] = json!({"artifact":"score_lift_backlog","source_sha256":case["inputs"]["score_lift_backlog"]["sha256"],
                    "review_pass_id":case["review_pass_id"],"item_id":item["id"],"field":"priority","value":item["priority"]});
            }
        }
        let normalized_items = backlog["items"].clone();
        let accepted = BTreeMap::from([
            ("proposal_review_summary".into(), summary.to_string()),
            ("score_lift_backlog".into(), backlog.to_string()),
            (
                "proposal_fact_digest".into(),
                originals["proposal_fact_digest"].clone(),
            ),
            ("run_state".into(), originals["run_state"].clone()),
        ]);
        let validation = handoff::validate_review_acceptance(
            &pool,
            run.id,
            &source.to_string(),
            generation,
            &accepted,
        )
        .await;
        if case["case_id"] == "p070-r14" {
            // Some ADV IDs were created by the historical aggregator and have
            // no literal source identity. The old frozen run retains its exact
            // inputs; it cannot silently enroll in the v1 source contract.
            assert!(validation.is_err(), "ambiguous historical source must hold");
            assert_eq!(backlog["items"], original_items);
            packages.push(json!({"case_id":case["case_id"],"runtime_status":"hold_ambiguous_historical_origin","original_inputs":originals}));
            continue;
        }
        if case["case_id"] == "p070-r4" {
            // The original aggregator selected nine obligations and omitted
            // four advisory source IDs. Preserve its frozen semantics and the
            // external hold; do not silently add obligations on v1 enrollment.
            assert!(validation.is_err());
            assert_eq!(backlog["items"], normalized_items);
            assert!(original_items
                .as_array()
                .unwrap()
                .iter()
                .any(|i| i["id"] == "P070-OBSROLL-R4-003" && i["status"] == "external_hold"));
            packages.push(json!({"case_id":case["case_id"],"runtime_status":"hold_legacy_aggregation_source_coverage","original_inputs":originals}));
            continue;
        }
        if case["case_id"] == "p106-r5" {
            // This advisory was created by aggregation with an explicit empty
            // source list. Its role survives in the old run; origin stays
            // unknown instead of being assigned to an unrelated reviewer.
            assert!(validation.is_err());
            assert_eq!(backlog["items"], normalized_items);
            packages.push(json!({"case_id":case["case_id"],"runtime_status":"hold_legacy_empty_source_identity","original_inputs":originals}));
            continue;
        }
        validation.unwrap_or_else(|e| panic!("{}: {e:#}", case["case_id"]));
        publish_archive(&pool, run.id, source, "accepted-archive-pass", accepted).await;
        let selected = format!("state_4_proposal_reviewed__to__state_5_proposal_refined__0");
        handoff::pin_writer_transition(
            &pool,
            run.id,
            "state_4_proposal_reviewed",
            "state_5_proposal_refined",
            &selected,
            &plan,
        )
        .await
        .unwrap();
        workflow_conflicts::upsert_transition_cursor(
            &pool,
            &WorkflowTransitionCursorRecord {
                schema_version: WorkflowTransitionCursorRecord::SCHEMA_VERSION.into(),
                run_id: run.id.to_string(),
                current_state_id: "state_4_proposal_reviewed".into(),
                cursor_status: "graph_transition_selected".into(),
                resume_policy: "continue_from_selected_transition".into(),
                selected_transition_id: Some(selected),
                selected_next_state_id: Some("state_5_proposal_refined".into()),
                conflict_id: None,
                conflict_fingerprint: None,
                candidate_transition_hash: Some("archive-original".into()),
                terminal_failure_reason: None,
                updated_at: Utc::now(),
            },
        )
        .await
        .unwrap();
        let stage = stages::find_by_id(&pool, writer).await.unwrap().unwrap();
        let task = plan.states["state_5_proposal_refined"].tasks[0].clone();
        let mut deliveries = Vec::new();
        for versioned in [false, true] {
            plan.versioned_outputs = versioned;
            let handoff = handoff::prepare_writer_handoff(&pool, run.id, &stage, &plan, &task)
                .await
                .unwrap()
                .unwrap();
            let records = handoff::verified_inputs(&pool, run.id, &handoff)
                .await
                .unwrap();
            for _ in 0..30 {
                let started = std::time::Instant::now();
                let repeated = handoff::verified_inputs(&pool, run.id, &handoff)
                    .await
                    .unwrap();
                assert_eq!(repeated.len(), 7);
                measurements.push(started.elapsed().as_secs_f64() * 1000.0);
            }
            assert_eq!(records.len(), 7);
            let delivered: Value = serde_json::from_str(
                &records
                    .iter()
                    .find(|r| r.name == "score_lift_backlog")
                    .unwrap()
                    .content,
            )
            .unwrap();
            assert_eq!(
                delivered["items"], normalized_items,
                "IDs, all links, roles, waits and original conditions survive"
            );
            if case["case_id"] == "p106-r4" {
                assert_eq!(summary["average_score"], 8.7);
                assert_eq!(summary["min_individual_score"], 8.0);
                assert_eq!(summary["blocker_count"], 4);
                assert_eq!(
                    delivered["items"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .find(|i| i["id"] == "P106-R4-SL-NB-001")
                        .unwrap()["source_issue_ids"]
                        .as_array()
                        .unwrap()
                        .len(),
                    3
                );
            }
            deliveries.push(
                records
                    .iter()
                    .map(|r| (&r.name, &r.sha256, &r.content))
                    .map(|(n, h, c)| (n.clone(), h.clone(), c.clone()))
                    .collect::<Vec<_>>(),
            );
            if versioned {
                packages.push(json!({"case_id":case["case_id"],"runtime_status":"verified","original_inputs":originals,
                "delivered_inputs":records.iter().map(|r|json!({"name":r.name,"producing_generation":r.generation,"source_sha256":r.sha256,"content":r.content})).collect::<Vec<_>>()}));
            }
        }
        assert_eq!(deliveries[0], deliveries[1]);
    }
    assert_eq!(verified_hashes, 48);
    if let Some(output) = std::env::var_os("CHAINWORKS_REVIEW_CONTEXT_ARCHIVE_REPORT") {
        measurements.sort_by(f64::total_cmp);
        let p95 = measurements[((measurements.len() as f64 * 0.95).ceil() as usize) - 1];
        let path = std::path::Path::new(&output);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(path,serde_json::to_vec_pretty(&json!({"schema_version":"review_context_archive_replay_v1","verified_original_hashes":verified_hashes,
            "delivery_samples":measurements.len(),"package_verification_p95_ms":p95,"measurement_scope":"in_memory_SQLite_verified_inputs_includes_exact_source_reconstruction_checks_excludes_ACP_and_provider",
            "frozen_behavior":frozen_behavior,"packages":packages})).unwrap()).unwrap();
    }
}
