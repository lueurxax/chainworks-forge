use super::*;
use crate::run_carry_forward::readback::{report_fields, ReadbackConfig};
use serde_json::{json, Value};

/// Build the receipt that a release settles, from the run's durable records.
async fn receipt(pool: &PgPool, config: ReadbackConfig, run: RunId, delivery: &DeliveryConfiguration) -> Value {
    let events = crate::event_bus::new_bus(16);
    let queue = WorkQueue::new(pool.clone());
    let orchestrator = Arc::new(Orchestrator::new(pool.clone(), events.clone(), queue.clone()));
    let executor = BackgroundExecutor::new(pool.clone(), queue, orchestrator, Arc::new(AcpRuntimeManager::new_with_adapters(vec![])), events)
        .with_continuation_readback(config);
    let run = runs::find_by_id(pool, run).await.unwrap().unwrap();
    // Explicit failed fixture result: no provider, git, bundle, upload or release runs.
    let failed = ReleaseResult { git_manifest: None, git_receipt: None, bundle_manifest: None, upload_receipt: None, succeeded: false,
        failure_stage: Some("git".into()), failure_reason: Some("fixture failure".into()) };
    let receipt = executor.build_release_delivery_receipt(&run, delivery, &failed, "Fixture", None).await.unwrap().unwrap();
    serde_json::to_value(receipt).unwrap()
}

#[tokio::test]
async fn p039_nonempty_report_and_receipt_persist_middle_chain_provenance() {
    let temp = tempfile::tempdir().unwrap();
    let db_url = temp.path().join("readback.db").display().to_string();
    let pool = crate::pg_fixture::registered(&db_url).await.unwrap();
    let (a, b, c) = (RunId::new(), RunId::new(), RunId::new());
    let (incoming, outgoing) = (uuid::Uuid::new_v4().to_string(), uuid::Uuid::new_v4().to_string());
    let workspace = temp.path().to_str().unwrap();
    sqlx::query("INSERT INTO ideas(id,title,body,created_at) VALUES ($1,'P039 fixture','Body','2026-09-20T00:00:00Z')")
        .bind(a.to_string()).execute(&pool).await.unwrap();
    for (run, status) in [(a, "completed"), (b, "blocked")] {
        sqlx::query("INSERT INTO runs(id,idea_id,status,workflow_id,workflow_title,workspace_root,artifact_root,worktree_root,started_at) VALUES ($1,$2,$3,'fixture','Fixture',$4,$4,$4,'2026-09-20T00:00:00Z')")
            .bind(run.to_string()).bind(a.to_string()).bind(status).bind(workspace).execute(&pool).await.unwrap();
    }
    let config = ReadbackConfig { enabled: false, reconcile_available: true };
    let manifest_hash = "e".repeat(64);
    // These are metadata fixtures, not preparation/activation or release-admission
    // proof. No execution fence is removed or bypassed to exercise the readback.
    for (operation, source, successor, phase) in [(&incoming, a, b, "activated"), (&outgoing, b, c, "needs_reconciliation")] {
        sqlx::query("INSERT INTO command_journal(id,command_type,payload_json,created_at) VALUES ($1,'ContinueBlocked','{}','2026-09-20T00:00:00Z')")
            .bind(operation).execute(&pool).await.unwrap();
        sqlx::query("INSERT INTO run_continuations(operation_id,source_run_id,idea_id,reserved_successor_run_id,successor_run_id,caller_fingerprint,caller_request_id,intent_sha256,profile,phase,plan_ref,plan_sha256,target_ref,source_witness_sha256,manifest_ref,manifest_sha256,journal_id,holds_json,created_at,updated_at,deadline_at) VALUES ($1,$2,$3,$4,$5,'fixture',$6,$7,'implementation_restart_v1',$8,'fixture-plan',$9,'fixture-target',$10,'fixture-manifest',$11,$12,$13,'2026-09-20T00:00:00Z','2026-09-20T00:00:00Z','2026-09-21T00:00:00Z')")
            .bind(operation).bind(source.to_string()).bind(a.to_string()).bind(successor.to_string())
            .bind((phase == "activated").then(|| successor.to_string())).bind(operation).bind("a".repeat(64)).bind(phase)
            .bind("b".repeat(64)).bind("c".repeat(64)).bind(&manifest_hash).bind(operation)
            .bind(if phase == "activated" { "[]" } else { "[\"effect_outcome_unknown\"]" }).execute(&pool).await.unwrap();
    }
    let mut expected = Vec::new();
    for (ordinal, name, role, schema, content) in [
        (0, "proposal_current", "execution_seed", "approved_proposal_v1", r#"{"proposal":"nonempty fixture seed"}"#),
        (1, "proposal_review", "reference_only", "proposal_review_v1", r#"{"review":"nonempty historical reference"}"#),
    ] {
        let digest = db::evidence_spool::sha256_hex(content.as_bytes());
        let artifact = Artifact { id: domain::ids::ArtifactId::new(), run_id: a, stage_id: "fixture".into(), agent_id: "fixture".into(), name: name.into(),
            contract_id: schema.into(), format: ArtifactFormat::Json, file_path: format!("chainworks://runs/{a}/workflow-outputs/1/{name}"),
            checksum_sha256: Some(digest.clone()), size_bytes: Some(content.len() as i64), provider: "fixture".into(), model: None,
            created_at: chrono::Utc::now(), is_pinned: false, report_kind: None, report_version: None, agent_execution_id: None };
        artifacts::insert(&pool, &artifact).await.unwrap();
        let input = uuid::Uuid::new_v4().to_string();
        sqlx::query("INSERT INTO run_continuation_inputs(input_id,operation_id,ordinal,successor_run_id,role,source_kind,source_id,source_run_id,original_artifact_id,source_schema,content_sha256,target_logical_name,target_relative_path,installed,historical_relation_json) VALUES ($1,$2,$3,$4,$5,'artifact',$6,$7,$6,$8,$9,$10,$10,1,'{}')")
            .bind(&input).bind(&incoming).bind(ordinal).bind(b.to_string()).bind(role).bind(artifact.id.to_string()).bind(a.to_string())
            .bind(schema).bind(&digest).bind(name).execute(&pool).await.unwrap();
        expected.push((input, schema, digest));
    }
    let delivery = DeliveryConfiguration { repo_identifier: "fixture".into(), repo_root: workspace.into(), base_branch: "main".into(),
        worktree_base_path: workspace.into(), target_branch: "fixture/target".into(), release_target_id: None, release_mode: None };
    let fields = report_fields(&pool, b, config).await.unwrap();
    assert_eq!(fields.carry_forward_input_provenance.len(), 2);
    let before = receipt(&pool, config, b, &delivery).await;
    pool.close().await;

    let pool = crate::pg_fixture::registered(&db_url).await.unwrap();
    let reopened = receipt(&pool, config, b, &delivery).await;
    assert_eq!(reopened["carry_forward_readback"], before["carry_forward_readback"]);
    for (name, value) in [("run_report", serde_json::to_value(&fields).unwrap()), ("delivery_receipt", reopened)] {
        assert_eq!(value["continued_from_run_id"], a.to_string(), "{name}");
        assert!(value["continued_as_run_id"].is_null(), "{name}");
        assert_eq!(value["carry_forward_readback"]["incoming"]["operation_id"], incoming);
        assert_eq!(value["carry_forward_readback"]["outgoing"]["operation_id"], outgoing);
        assert_eq!(value["carry_forward_readback"]["outgoing"]["phase"], "needs_reconciliation");
        let bindings = value["carry_forward_input_provenance"].as_array().unwrap();
        assert_eq!(bindings.len(), 2);
        for (binding, (input, schema, digest)) in bindings.iter().zip(&expected) {
            assert_eq!(binding["input_id"], *input);
            assert_eq!(binding["operation_id"], incoming);
            assert_eq!(binding["source_schema"], *schema);
            assert_eq!(binding.get("source_schema_sha256"), Some(&Value::Null));
            assert_eq!(binding["content_sha256"], format!("sha256:{digest}"));
            assert_eq!(binding["manifest_sha256"], format!("sha256:{manifest_hash}"));
        }
        if name == "delivery_receipt" {
            assert_eq!(value["release_result"]["succeeded"], false);
            assert_eq!(value["release_result"]["failure_stage"], "git");
        }
    }
    let aborting = db::repos::run_continuations::begin_abort(&pool, &outgoing, 1).await.unwrap();
    db::repos::run_continuations::finish_abort(&pool, &outgoing, aborting.version).await.unwrap();
    let after = serde_json::to_value(report_fields(&pool, b, config).await.unwrap()).unwrap();
    for value in [after, receipt(&pool, config, b, &delivery).await] {
        assert_eq!(value["continued_from_run_id"], a.to_string());
        assert_eq!(value["carry_forward_readback"]["incoming"]["operation_id"], incoming);
        assert!(value["carry_forward_readback"]["outgoing"].is_null());
        assert_eq!(value["carry_forward_input_provenance"], json!(fields.carry_forward_input_provenance));
    }
    assert_eq!(pg_test_support::scalar!(i64; &pool, "SELECT count(*) FROM agent_executions"), 0);
    pool.close().await;
}
