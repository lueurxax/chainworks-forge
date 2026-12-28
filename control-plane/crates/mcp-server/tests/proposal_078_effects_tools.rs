#[path = "../../domain/test-support/records.rs"]
mod test_records;

use std::sync::Arc;

use auth::{Principal, PrincipalClass};
use chrono::Utc;
use db::repos::{ideas, runs, side_effects, stages};
use domain::idea::Idea;
use domain::ids::{IdeaId, RunId, StageExecutionId};
use domain::run::Run;
use domain::side_effect::{EffectKind, SideEffect, SideEffectId, SideEffectStatus};
use domain::stage::{StageExecution, StageStatus};
use domain::CapabilityToolId;
use mcp_server::{request_context, tools};
use serde_json::{json, Value};
use tempfile::TempDir;

fn make_run(run_id: RunId, idea_id: IdeaId, artifact_root: &str) -> Run {
    Run {
        id: run_id,
        workflow_id: "proposal-078".into(),
        workflow_title: "P078".into(),
        artifact_root: artifact_root.into(),
        current_state: Some("state_1".into()),
        ..crate::test_records::test_run(idea_id)
    }
}

fn make_stage(stage_execution_id: StageExecutionId, run_id: RunId) -> StageExecution {
    StageExecution {
        id: stage_execution_id,
        stage_id: "state_1".into(),
        label: "State 1".into(),
        ..crate::test_records::test_stage(run_id)
    }
}

const EFFECTS_TOOLS: [(&str, &str, CapabilityToolId); 6] = [
    ("effects.list", "effects_list", CapabilityToolId::EffectsList),
    ("effects.inspect", "effects_inspect", CapabilityToolId::EffectsInspect),
    ("effects.reconcile", "effects_reconcile", CapabilityToolId::EffectsReconcile),
    ("effects.mark_conflict", "effects_mark_conflict", CapabilityToolId::EffectsMarkConflict),
    ("effects.mark_unrecoverable", "effects_mark_unrecoverable", CapabilityToolId::EffectsMarkUnrecoverable),
    ("effects.clear_after_manual_verification", "effects_clear_after_manual_verification", CapabilityToolId::EffectsClearAfterManualVerification),
];

fn op_principal() -> Principal {
    Principal::new("operator", PrincipalClass::Operator)
}

async fn set_versioned_api(pool: &sqlx::PgPool) {
    sqlx::query("UPDATE runs SET workflow_snapshot_json=$1")
        .bind(r#"{"workflow":{"execution":{"artifact_transport":"versioned_api"}}}"#)
        .execute(pool)
        .await
        .unwrap();
}

fn conflict_args(effect_id: &SideEffectId) -> Value {
    let decision_json = json!({
        "schema_version": "side_effect_decision_v1",
        "decision": "conflict",
        "operator_notes": "Remote state diverged from local release ledger evidence."
    })
    .to_string();
    json!({
        "effect_id": effect_id.to_string(),
        "disposition_id": uuid::Uuid::new_v4().to_string(),
        "decision_json": decision_json
    })
}

fn new_mcp_server(pool: &sqlx::PgPool) -> mcp_server::server::McpServer {
    let handler = engine::command_handler::CommandHandler::new(
        pool.clone(),
        engine::event_bus::new_bus(8),
        engine::work_queue::WorkQueue::new(pool.clone()),
    );
    mcp_server::server::McpServer::new(pool.clone(), Arc::new(handler), auth::PrincipalTable::test_fixture())
}

async fn seed_effect(
    tempdir: &TempDir,
    effect_kind: EffectKind,
    evidence_root: Option<String>,
) -> (sqlx::PgPool, SideEffectId) {
    let pool = crate::pg_fixture::open("").await.unwrap();
    db::writer::register_shared_writer(&pool, Arc::new(db::writer::DbWriter::new(pool.clone())))
        .await
        .unwrap();
    let (idea_id, run_id, stage_execution_id, effect_id) =
        (IdeaId::new(), RunId::new(), StageExecutionId::new(), SideEffectId::new());
    let artifact_root = tempdir.path().join("run-artifacts");
    std::fs::create_dir_all(&artifact_root).unwrap();

    ideas::insert(&pool, &Idea {
        id: idea_id, title: "P078 idea".into(), body: "Body".into(), ..crate::test_records::test_idea()
    }).await.unwrap();
    runs::insert(&pool, &make_run(run_id, idea_id, &artifact_root.to_string_lossy())).await.unwrap();
    stages::insert(&pool, &make_stage(stage_execution_id, run_id)).await.unwrap();
    side_effects::insert(&pool, &SideEffect {
        id: effect_id.clone(), run_id, stage_execution_id, agent_execution_id: None, effect_kind,
        target_key: "release-target".into(), idempotency_key: "p078:test:key".into(),
        idempotency_key_version: 1, request_fingerprint: "sha256:test".into(),
        request_fingerprint_version: 1, status: SideEffectStatus::NeedsReconciliation,
        owner_instance_id: None, lease_acquired_at: None, lease_renewed_at: None,
        lease_expires_at: None, deadline_at: None, external_write_started_at: None,
        external_write_attempted: true, attempt_budget_remaining: 0, expected_evidence_json: None,
        observed_evidence_summary_json: Some(json!({ "summary": "seeded-for-p078-reconcile" }).to_string()),
        evidence_root, last_error_kind: Some("ambiguous_outcome".into()),
        last_error: Some("seeded last error".into()), settlement_txn_id: None,
        created_at: Utc::now(), updated_at: Utc::now(),
    }).await.unwrap();

    (pool, effect_id)
}

#[test]
fn proposal_078_effects_capability_ids_are_registered() {
    for &(name, _, id) in &EFFECTS_TOOLS {
        assert_eq!(tools::capability_id_for(name), Some(id));
    }
}

#[test]
fn proposal_078_effects_tool_specs_cover_all_capability_ids() {
    let specs = tools::effects::tool_specs();
    let names: Vec<&str> = specs.iter().map(|t| t.name.as_str()).collect();
    for &(required, _, _) in &EFFECTS_TOOLS {
        assert!(names.contains(&required), "tool_specs must include {required}");
    }
}

#[test]
fn proposal_078_mcp_tool_for_effects_capability_ids() {
    for &(expected_name, _, id) in &EFFECTS_TOOLS {
        assert_eq!(tools::mcp_tool_for(id).name, expected_name);
    }
}

#[test]
fn proposal_078_canonical_tool_name_underscore_variants() {
    for &(expected_canonical, underscore, _) in &EFFECTS_TOOLS {
        assert_eq!(tools::canonical_tool_name(underscore), expected_canonical);
    }
}

#[test]
fn proposal_078_effects_tools_in_all_capability_ids() {
    let all_ids = tools::all_capability_tool_ids();
    for &(_, _, id) in &EFFECTS_TOOLS {
        assert!(all_ids.contains(&id), "all_capability_tool_ids must include {id:?}");
    }
}

#[test]
fn proposal_078_effects_tools_in_all_tool_specs() {
    let specs = tools::all_tool_specs();
    let names: Vec<&str> = specs.iter().map(|t| t.name.as_str()).collect();
    for &(required, _, _) in &EFFECTS_TOOLS {
        assert!(names.contains(&required), "all_tool_specs must include {required}");
    }
}

#[test]
fn proposal_078_effects_mark_conflict_is_public_operator_tool() {
    assert_eq!(tools::capability_id_for("effects.mark_conflict"), Some(CapabilityToolId::EffectsMarkConflict));
    assert!(tools::all_capability_tool_ids().contains(&CapabilityToolId::EffectsMarkConflict));
}

#[tokio::test]
async fn proposal_078_effects_mark_conflict_applies_operator_disposition() {
    let tempdir = tempfile::tempdir().unwrap();
    let (pool, effect_id) = seed_effect(&tempdir, EffectKind::GitPush, None).await;
    let principal = Principal::new("operator-test", PrincipalClass::Operator);
    let payload = tools::effects::handle_effects_mark_conflict(&pool, &conflict_args(&effect_id), &principal).await.unwrap();
    assert_eq!(payload["status"], "applied");
    assert_eq!(payload["new_status"], "conflict");
    let loaded = side_effects::find_by_id(&pool, &effect_id).await.unwrap().expect("effect must remain durable");
    assert_eq!(loaded.status, SideEffectStatus::Conflict);
}

#[tokio::test]
async fn native_git_recovery_holds_an_unverifiable_receiver() {
    let tempdir = tempfile::tempdir().unwrap();
    let (pool, effect_id) = seed_effect(&tempdir, EffectKind::GitPush, None).await;
    set_versioned_api(&pool).await;
    let params = json!({
        "effect_id": effect_id, "disposition_id": uuid::Uuid::new_v4(),
        "decision_json": json!({
            "schema_version": "side_effect_decision_v1", "decision": "manual_verified",
            "effect_id": effect_id, "verified_ref": "refs/heads/release/test",
            "verified_commit": "a".repeat(40), "operator_notes": "Verified separately."
        }).to_string()
    });
    let disposition = tools::effects::handle_effects_clear_after_manual_verification(&pool, &params, &op_principal()).await;
    assert!(disposition.is_err(), "operator text alone cleared an unverified push");
    assert_eq!(side_effects::find_by_id(&pool, &effect_id).await.unwrap().unwrap().status, SideEffectStatus::NeedsReconciliation);
    let read = tools::effects::handle_effects_reconcile(&pool, &params, &op_principal()).await.unwrap();
    assert_eq!(read["report_details"]["receiver_verification"]["status"], "unavailable");
    assert!(read["report_details"]["receipt"].is_null());
}

#[tokio::test]
async fn proposal_081_effects_mark_conflict_claims_mcp_idempotency_in_write_unit() {
    let tempdir = tempfile::tempdir().unwrap();
    let (pool, effect_id) = seed_effect(&tempdir, EffectKind::GitPush, None).await;
    let principal = Principal::new("operator-test", PrincipalClass::Operator);
    let (key, row_id) = (uuid::Uuid::now_v7().to_string(), "p081.agent_operator.mcp_tools_call.command");

    let payload = request_context::scope_idempotency_key(
        Some(key.clone()),
        request_context::scope_idempotency_request_hash(
            Some("sha256:p081-effects-request".to_string()),
            request_context::scope_boundary_row_id(
                Some(row_id.to_string()),
                tools::effects::handle_effects_mark_conflict(&pool, &conflict_args(&effect_id), &principal),
            ),
        ),
    ).await.unwrap();

    let journal_id = payload["journal_id"].as_str().expect("journal_id");
    let idempotency: (String, Option<String>, Option<String>) = sqlx::query_as(
        "SELECT result_json, command_journal_id, row_id FROM mcp_command_idempotency WHERE idempotency_key = $1",
    ).bind(&key).fetch_one(&pool).await.expect("effects write unit must claim MCP idempotency row");
    assert_eq!(idempotency.0, db::repos::mcp_command_idempotency::PENDING_SENTINEL);
    assert!(idempotency.1.is_none());
    assert_eq!(idempotency.2.as_deref(), Some(row_id));

    let journal: (String, String, Option<String>) = sqlx::query_as(
        "SELECT result_status, mcp_idempotency_key, boundary_row_id FROM command_journal WHERE id = $1",
    ).bind(journal_id).fetch_one(&pool).await.expect("effects write unit must record command_journal row");
    assert_eq!(journal.0, "completed");
    assert_eq!(journal.1, key);
    assert_eq!(journal.2.as_deref(), Some(row_id));
}

#[test]
fn proposal_078_graphql_does_not_expose_effects_mutation() {
    for spec in &tools::effects::tool_specs() {
        assert!(spec.name.starts_with("effects."), "got: {}", spec.name);
        assert!(!spec.name.contains("mutation"));
    }
}

#[tokio::test]
async fn versioned_reconciliation_ignores_stale_files_and_returns_its_report_over_mcp() {
    let tempdir = TempDir::new().unwrap();
    let (pool, effect_id) = seed_effect(&tempdir, EffectKind::GitPush, None).await;
    let artifact_root = tempdir.path().join("run-artifacts");
    std::fs::write(artifact_root.join("git-push.json"), br#"{"commit_sha":"stale"}"#).unwrap();
    set_versioned_api(&pool).await;
    let result = tools::effects::handle_effects_reconcile(&pool, &json!({"effect_id": effect_id.to_string()}), &op_principal()).await.unwrap();
    assert_eq!(result["readback_source"], "side_effects_ledger");
    assert!(result["report_details"]["receipt"].is_null() && result["report_path"].is_null());
    assert_eq!(std::fs::read_dir(artifact_root).unwrap().count(), 1);
}

#[tokio::test]
async fn proposal_078_effects_reconcile_returns_file_backed_report_under_evidence_root() {
    let tempdir = tempfile::tempdir().unwrap();
    let evidence_root = tempdir.path().join("run-artifacts").join("effect-evidence");
    std::fs::create_dir_all(&evidence_root).unwrap();
    let receipt_path = evidence_root.join("git-push.json");
    std::fs::write(&receipt_path, serde_json::to_vec_pretty(&json!({"status": "success", "remote": "origin", "commit": "abc123"})).unwrap()).unwrap();

    let (pool, effect_id) = seed_effect(&tempdir, EffectKind::GitPush, Some(evidence_root.to_string_lossy().into_owned())).await;
    let payload = tools::effects::handle_effects_reconcile(&pool, &json!({ "effect_id": effect_id.to_string() }), &op_principal()).await.unwrap();

    assert_ne!(payload["readback_source"], "local_ledger");
    let report_path = payload["report_path"].as_str().expect("report_path");
    assert_eq!(payload["reconciliation_report_path"], report_path);
    assert!(std::path::Path::new(report_path).is_file());
    assert!(std::fs::canonicalize(report_path).unwrap().starts_with(std::fs::canonicalize(&evidence_root).unwrap()));
    assert_eq!(payload["report_details"]["effect_kind"], "git_push");
    assert_eq!(payload["report_details"]["matched_evidence_kind"], "git_push_receipt");
    assert_eq!(payload["report_details"]["matched_path"], receipt_path.to_string_lossy().to_string());

    let report: Value = serde_json::from_slice(&std::fs::read(report_path).unwrap()).unwrap();
    assert_eq!(report["effect_kind"], "git_push");
    assert_eq!(report["readback_source"], payload["readback_source"]);
    assert_eq!(report["report_details"], payload["report_details"]);
}

#[tokio::test]
async fn proposal_078_effects_reconcile_uses_effect_scoped_fallback_report_path() {
    let tempdir = tempfile::tempdir().unwrap();
    let artifact_root = tempdir.path().join("run-artifacts");
    let release_dir = artifact_root.join("release");
    std::fs::create_dir_all(&release_dir).unwrap();
    let receipt_path = release_dir.join("connect-upload.json");
    std::fs::write(&receipt_path, serde_json::to_vec_pretty(&json!({"status": "uploaded", "buildNumber": "42"})).unwrap()).unwrap();

    let (pool, effect_id) = seed_effect(&tempdir, EffectKind::ConnectUpload, None).await;
    let payload = tools::effects::handle_effects_reconcile(&pool, &json!({ "effect_id": effect_id.to_string() }), &op_principal()).await.unwrap();

    assert_ne!(payload["readback_source"], "local_ledger");
    let report_path = payload["report_path"].as_str().expect("report_path");
    assert!(std::path::Path::new(report_path).is_file());
    let expected_prefix = artifact_root.join("side-effects").join(effect_id.to_string()).join("reconciliation");
    assert!(std::fs::canonicalize(report_path).unwrap().starts_with(std::fs::canonicalize(&expected_prefix).unwrap()));
    assert_eq!(payload["report_details"]["effect_kind"], "connect_upload");
    assert_eq!(payload["report_details"]["matched_evidence_kind"], "connect_upload_receipt");
    assert_eq!(payload["report_details"]["matched_path"], receipt_path.to_string_lossy().to_string());
}

#[tokio::test]
async fn native_git_recovery_force_reconcile_preserves_original_effect() -> anyhow::Result<()> {
    verify_native_force_denial(EffectKind::GitPush, "GIT_PUSH_RECONCILIATION_REQUIRED").await
}

#[tokio::test]
async fn p117_connect_force_reconcile_preserves_original_effect() -> anyhow::Result<()> {
    verify_native_force_denial(EffectKind::ConnectUpload, "CONNECT_UPLOAD_RECONCILIATION_REQUIRED").await
}

const FORCE_DECISION: &str = r#"{"schema_version":"side_effect_decision_v1","decision":"manual_verified","operator_notes":"Operator independently checked the outcome."}"#;

async fn force_reconcile(
    server: &mcp_server::server::McpServer,
    effect: &SideEffectId,
    request_id: uuid::Uuid,
    decision: &str,
) -> anyhow::Result<mcp_server::protocol::JsonRpcResponse> {
    let request = serde_json::from_value(json!({
        "jsonrpc": "2.0", "id": 1, "method": "tools/call",
        "params": {"name": "side_effects.force_reconcile", "arguments": {
            "side_effect_id": effect, "caller_request_id": request_id, "decision_json": decision
        }}
    }))?;
    Ok(server.handle_request(request, &Principal::new("test-operator", PrincipalClass::Operator)).await)
}

/// A commit or an archive is local: there is no receiver to read back, so the
/// operator's decision settles it.
// boundary-no-op: same tool, principal rules and refusals; only the settlement row it writes is fixed.
#[tokio::test]
async fn proposal_078_force_reconcile_settles_a_local_release_effect_once() -> anyhow::Result<()> {
    for kind in [EffectKind::GitCommit, EffectKind::BuildArchive] {
        let tempdir = TempDir::new()?;
        let (pool, effect) = seed_effect(&tempdir, kind, None).await;
        set_versioned_api(&pool).await;
        let server = new_mcp_server(&pool);
        let request_id = uuid::Uuid::new_v4();
        for call in ["first", "replayed"] {
            let error = force_reconcile(&server, &effect, request_id, FORCE_DECISION).await?.error;
            assert!(error.is_none(), "{call} call: {error:?}");
        }

        assert_eq!(side_effects::find_by_id(&pool, &effect).await?.unwrap().status, SideEffectStatus::Reconciled);
        let settlements: Vec<(String, String, String, String, String)> = sqlx::query_as(
            "SELECT settlement_status,settlement_source,applied_by,disposition_id,decision_json FROM side_effect_settlements WHERE side_effect_id=$1",
        )
        .bind(effect.as_ref())
        .fetch_all(&pool)
        .await?;
        assert_eq!(settlements, [(
            "reconciled".into(), "mcp_operator".into(), "test-operator".into(), request_id.to_string(), FORCE_DECISION.into(),
        )]);
    }
    Ok(())
}

const NOT_PERFORMED: &str = r#"{"schema_version":"side_effect_decision_v1","decision":"not_performed","operator_notes":"The hook refused the commit."}"#;

async fn seed_native_effect(tempdir: &TempDir, kind: EffectKind) -> anyhow::Result<(sqlx::PgPool, SideEffectId)> {
    let (pool, effect) = seed_effect(tempdir, kind, None).await;
    set_versioned_api(&pool).await;
    sqlx::query("UPDATE side_effects SET idempotency_key='forge-release-v1:step'").execute(&pool).await?;
    Ok((pool, effect))
}

/// Both operator tools can say that a commit or an archive never happened. Only
/// that decision gives the step its key back.
// boundary-no-op: same tools and principal rules; the decision vocabulary gains one value.
#[tokio::test]
async fn proposal_078_not_performed_frees_a_versioned_local_step_through_both_tools() -> anyhow::Result<()> {
    for kind in [EffectKind::GitCommit, EffectKind::BuildArchive] {
        for tool in ["side_effects.force_reconcile", "effects.clear_after_manual_verification"] {
            let tempdir = TempDir::new()?;
            let (pool, effect) = seed_native_effect(&tempdir, kind.clone()).await?;
            let server = new_mcp_server(&pool);
            let operator = Principal::new("test-operator", PrincipalClass::Operator);
            let (request_id, key) = (uuid::Uuid::new_v4(), uuid::Uuid::now_v7().to_string());
            for call in ["first", "replayed"] {
                let reply = if tool == "side_effects.force_reconcile" {
                    force_reconcile(&server, &effect, request_id, NOT_PERFORMED).await?
                } else {
                    let params = json!({"effect_id": effect, "disposition_id": request_id, "decision_json": NOT_PERFORMED});
                    clear_through_mcp(&server, &operator, &params, &key).await?
                };
                assert!(reply.error.is_none(), "{tool} {call} call: {:?}", reply.error);
            }
            let resolved = side_effects::find_by_id(&pool, &effect).await?.unwrap();
            assert_eq!(resolved.status, SideEffectStatus::Reconciled);
            assert_eq!(resolved.idempotency_key, format!("released:{effect}:forge-release-v1:step"));
        }
    }
    Ok(())
}

#[tokio::test]
async fn proposal_078_not_performed_is_refused_for_a_file_run_and_as_a_conflict() -> anyhow::Result<()> {
    let tempdir = TempDir::new()?;
    let (pool, effect) = seed_effect(&tempdir, EffectKind::GitCommit, None).await;
    let server = new_mcp_server(&pool);
    let refused = force_reconcile(&server, &effect, uuid::Uuid::new_v4(), NOT_PERFORMED).await?.error;
    assert!(refused.is_some(), "a file run has no key to free");
    let journal: Vec<(String, String)> = sqlx::query_as("SELECT result_status,error FROM command_journal WHERE command_type='ForceReconcileSideEffect'")
        .fetch_all(&pool).await?;
    assert!(matches!(&journal[..], [(status, error)] if status == "failed" && error.contains("not_performed")), "{journal:?}");

    let params = json!({"effect_id": effect, "disposition_id": uuid::Uuid::new_v4(), "decision_json": NOT_PERFORMED});
    let conflict = tools::effects::handle_effects_mark_conflict(&pool, &params, &op_principal()).await;
    assert!(conflict.is_err_and(|e| e.to_string().contains("not_performed")));
    assert_eq!(side_effects::find_by_id(&pool, &effect).await?.unwrap().status, SideEffectStatus::NeedsReconciliation);
    Ok(())
}

async fn call_tool(server: &mcp_server::server::McpServer, name: &str, args: Value) -> anyhow::Result<mcp_server::protocol::JsonRpcResponse> {
    let request = serde_json::from_value(json!({
        "jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": name, "arguments": args}
    }))?;
    Ok(server.handle_request(request, &Principal::new("test-operator", PrincipalClass::Operator)).await)
}

fn decision_text(value: &str) -> String {
    json!({"schema_version": "side_effect_decision_v1", "decision": value, "operator_notes": format!("Operator decided {value}.")}).to_string()
}

async fn decide(server: &mcp_server::server::McpServer, tool: &str, effect: &SideEffectId, value: &str) -> anyhow::Result<mcp_server::protocol::JsonRpcResponse> {
    call_tool(server, tool, json!({
        "effect_id": effect, "disposition_id": uuid::Uuid::new_v4(), "decision_json": decision_text(value),
        "idempotency_key": uuid::Uuid::now_v7().to_string()
    })).await
}

/// `conflict` and `unrecoverable` still block the run, so the next step that
/// `effects.reconcile` recommends for them must be accepted.
#[tokio::test]
async fn proposal_078_an_interim_decision_does_not_block_the_final_one() -> anyhow::Result<()> {
    const CLEAR: &str = "effects.clear_after_manual_verification";
    let (conflict, unrecoverable) = (("effects.mark_conflict", "conflict"), ("effects.mark_unrecoverable", "unrecoverable"));
    for interim in [vec![conflict], vec![unrecoverable], vec![conflict, unrecoverable]] {
        let tempdir = TempDir::new()?;
        let (pool, effect) = seed_native_effect(&tempdir, EffectKind::GitCommit).await?;
        let server = new_mcp_server(&pool);
        for (tool, value) in &interim {
            let reply = decide(&server, tool, &effect, value).await?;
            assert!(reply.error.is_none(), "{interim:?}: {tool}: {:?}", reply.error);
            let held = side_effects::find_by_id(&pool, &effect).await?.unwrap();
            assert!(held.status.is_unresolved(), "{interim:?}: {} still blocks the run", held.status);
        }
        let read = call_tool(&server, "effects.reconcile", json!({"effect_id": effect})).await?.result.unwrap();
        assert!(read["content"][0]["text"].as_str().unwrap().contains(CLEAR), "{interim:?}: {read}");

        let cleared = decide(&server, CLEAR, &effect, "manual_verified").await?;
        assert!(cleared.error.is_none(), "{interim:?}: {:?}", cleared.error);
        assert_eq!(side_effects::find_by_id(&pool, &effect).await?.unwrap().status, SideEffectStatus::Reconciled);
    }
    Ok(())
}

/// `side_effects.force_reconcile` resolves the effect, so it refuses a decision
/// which says that the effect is not resolved.
#[tokio::test]
async fn proposal_078_force_reconcile_refuses_a_decision_that_resolves_nothing() -> anyhow::Result<()> {
    for (value, tool) in [("conflict", "effects.mark_conflict"), ("unrecoverable", "effects.mark_unrecoverable")] {
        let tempdir = TempDir::new()?;
        let (pool, effect) = seed_native_effect(&tempdir, EffectKind::GitCommit).await?;
        let server = new_mcp_server(&pool);
        let reply = force_reconcile(&server, &effect, uuid::Uuid::new_v4(), &decision_text(value)).await?;
        assert_effect_refusal(reply, Some(&effect), "invalid_disposition", tool, value);
        assert_eq!(side_effects::find_by_id(&pool, &effect).await?.unwrap().status, SideEffectStatus::NeedsReconciliation);
        let settlements: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM side_effect_settlements").fetch_one(&pool).await?;
        assert_eq!(settlements, 0);
        let journal: Vec<(String, String)> = sqlx::query_as("SELECT result_status,error FROM command_journal").fetch_all(&pool).await?;
        assert!(matches!(&journal[..], [(status, error)] if status == "failed" && error.contains(value)), "{journal:?}");

        // The recommended tool records the decision, and the run stays held.
        assert!(decide(&server, tool, &effect, value).await?.error.is_none());
        assert_eq!(side_effects::find_by_id(&pool, &effect).await?.unwrap().status.to_string(), value);
    }
    Ok(())
}

/// `effects.clear_after_manual_verification` resolves the effect as well.
#[tokio::test]
async fn proposal_078_clear_refuses_a_decision_that_resolves_nothing() -> anyhow::Result<()> {
    for (kind, versioned) in [(EffectKind::GitCommit, true), (EffectKind::BuildArchive, false), (EffectKind::GitPush, false)] {
        verify_clear_refuses_unresolving_decisions(kind, versioned).await?;
    }
    Ok(())
}

/// Checking the receiver cannot turn such a decision into a resolution, so the
/// reply names the tool that records it, not this one again.
#[tokio::test]
async fn proposal_078_clear_refuses_a_decision_that_resolves_no_delivery() -> anyhow::Result<()> {
    for kind in [EffectKind::GitPush, EffectKind::ConnectUpload] {
        verify_clear_refuses_unresolving_decisions(kind, true).await?;
    }
    Ok(())
}

async fn verify_clear_refuses_unresolving_decisions(kind: EffectKind, versioned: bool) -> anyhow::Result<()> {
    const CLEAR: &str = "effects.clear_after_manual_verification";
    let tempdir = TempDir::new()?;
    let (pool, effect) = if versioned {
        seed_native_effect(&tempdir, kind.clone()).await?
    } else {
        seed_effect(&tempdir, kind.clone(), None).await
    };
    let server = new_mcp_server(&pool);
    for (value, tool) in [("conflict", "effects.mark_conflict"), ("unrecoverable", "effects.mark_unrecoverable")] {
        let case = format!("{kind} versioned={versioned} {value}");
        let before = side_effects::find_by_id(&pool, &effect).await?.unwrap();
        let settlements = || sqlx::query_as::<_, (String, String)>("SELECT disposition_id,settlement_status FROM side_effect_settlements").fetch_all(&pool);
        let settled = settlements().await?;

        assert_effect_refusal(decide(&server, CLEAR, &effect, value).await?, Some(&effect), "invalid_disposition", tool, &case);
        let after = side_effects::find_by_id(&pool, &effect).await?.unwrap();
        assert_eq!((after.status, after.idempotency_key), (before.status, before.idempotency_key), "{case}");
        assert_eq!(settlements().await?, settled, "{case}");
        let traces: (i64, i64) = sqlx::query_as("SELECT (SELECT COUNT(*) FROM command_journal WHERE caller_tool=$1),(SELECT COUNT(*) FROM mcp_command_idempotency WHERE tool_name=$1)")
            .bind(CLEAR).fetch_one(&pool).await?;
        assert_eq!(traces, (0, 0), "{case}: refused before the command exists");

        // The recommended tool records the decision, and the run stays held.
        let marked = decide(&server, tool, &effect, value).await?;
        assert!(marked.error.is_none(), "{case}: {:?}", marked.error);
        assert_eq!(side_effects::find_by_id(&pool, &effect).await?.unwrap().status.to_string(), value, "{case}");
    }
    Ok(())
}

/// A decision that only the ledger can refuse, once the command has its journal
/// entry. Returns the refused call and the expected reason.
async fn seed_late_refusal(server: &mcp_server::server::McpServer, pool: &sqlx::PgPool, effect: &SideEffectId, case: &str) -> anyhow::Result<(&'static str, Value, &'static str)> {
    const CLEAR: &str = "effects.clear_after_manual_verification";
    let args = |value: &str| json!({
        "effect_id": effect, "disposition_id": uuid::Uuid::new_v4(), "decision_json": decision_text(value),
        "idempotency_key": uuid::Uuid::now_v7().to_string()
    });
    let refused = match case {
        "still executing" => {
            sqlx::query("UPDATE side_effects SET status='executing'").execute(pool).await?;
            (CLEAR, args("manual_verified"), "invalid_status_transition")
        }
        "reused disposition" | "replaced decision" => {
            let first = args("conflict");
            anyhow::ensure!(call_tool(server, "effects.mark_conflict", first.clone()).await?.error.is_none());
            if case == "reused disposition" {
                let mut reused = args("unrecoverable");
                reused["disposition_id"] = first["disposition_id"].clone();
                ("effects.mark_unrecoverable", reused, "disposition_payload_mismatch")
            } else {
                anyhow::ensure!(decide(server, "effects.mark_unrecoverable", effect, "unrecoverable").await?.error.is_none());
                let mut repeated = first;
                repeated["idempotency_key"] = json!(uuid::Uuid::now_v7().to_string());
                ("effects.mark_unrecoverable", repeated, "invalid_status_transition")
            }
        }
        other => anyhow::bail!("unknown case {other}"),
    };
    Ok(refused)
}

const LATE_REFUSALS: [&str; 3] = ["still executing", "reused disposition", "replaced decision"];

/// An audit must not show a refused decision as one that took effect.
#[tokio::test]
async fn proposal_078_a_late_refusal_is_journaled_as_failed_and_changes_nothing() -> anyhow::Result<()> {
    for case in LATE_REFUSALS {
        let tempdir = TempDir::new()?;
        let (pool, effect) = seed_native_effect(&tempdir, EffectKind::GitCommit).await?;
        let server = new_mcp_server(&pool);
        let (tool, args, reason) = seed_late_refusal(&server, &pool, &effect, case).await?;
        let ledger = || async {
            let effects: Vec<String> = sqlx::query_scalar("SELECT to_jsonb(e)::text FROM side_effects e").fetch_all(&pool).await?;
            let settlements: Vec<String> = sqlx::query_scalar("SELECT to_jsonb(s)::text FROM side_effect_settlements s").fetch_all(&pool).await?;
            anyhow::Ok((effects, settlements))
        };
        let before = ledger().await?;

        assert_effect_refusal(call_tool(&server, tool, args.clone()).await?, Some(&effect), reason, "effects.inspect", case);
        assert_eq!(ledger().await?, before, "{case}");
        let journal: Vec<(String, Option<String>)> = sqlx::query_as("SELECT result_status,error FROM command_journal WHERE mcp_idempotency_key=$1")
            .bind(args["idempotency_key"].as_str()).fetch_all(&pool).await?;
        assert!(matches!(&journal[..], [(status, Some(error))] if status == "failed" && error.starts_with(reason)), "{case}: {journal:?}");
    }
    Ok(())
}

/// A repeated request gets its refusal again: at once, after the time limit of
/// a request in flight, and when the effect could accept the decision by then.
#[tokio::test]
async fn proposal_078_a_repeated_refused_decision_is_refused_again() -> anyhow::Result<()> {
    for case in LATE_REFUSALS {
        let tempdir = TempDir::new()?;
        let (pool, effect) = seed_native_effect(&tempdir, EffectKind::GitCommit).await?;
        let server = new_mcp_server(&pool);
        let (tool, args, reason) = seed_late_refusal(&server, &pool, &effect, case).await?;
        for (repeat, change) in [
            ("first", None),
            ("at once", None),
            ("later", Some("UPDATE mcp_command_idempotency SET committed_at_ms=committed_at_ms-60000")),
            ("decidable", Some("UPDATE side_effects SET status='needs_reconciliation'")),
        ] {
            if let Some(change) = change {
                sqlx::query(change).execute(&pool).await?;
            }
            let reply = call_tool(&server, tool, args.clone()).await?;
            assert_effect_refusal(reply, Some(&effect), reason, "effects.inspect", &format!("{case}, {repeat}"));
        }
        let entries: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM command_journal WHERE mcp_idempotency_key=$1")
            .bind(args["idempotency_key"].as_str()).fetch_one(&pool).await?;
        assert_eq!(entries, 1, "{case}: a repeat is not a new command");
    }
    Ok(())
}

/// Give the seeded run a failed release gate of the versioned workflow.
async fn seed_failed_versioned_gate(tempdir: &TempDir, kind: EffectKind) -> anyhow::Result<(sqlx::PgPool, SideEffectId, StageExecutionId)> {
    const GATE: &str = "state_11_manual_release";
    let (pool, effect) = seed_native_effect(tempdir, kind).await?;
    let examples = concat!(env!("CARGO_MANIFEST_DIR"), "/../../../examples");
    let plan = workflow::compiler::compile(&format!("{examples}/workflows/full-mvp-live.yaml"), &format!("{examples}/agents/agents.yaml"))?;
    assert!(plan.versioned_outputs);
    sqlx::query("UPDATE runs SET status='blocked',current_state=$1,workflow_snapshot_json=$2,workflow_snapshot_hash=$3,catalog_snapshot_json=$4,catalog_snapshot_hash=$5")
        .bind(GATE).bind(plan.workflow_snapshot_json).bind(plan.workflow_snapshot_hash)
        .bind(plan.catalog_snapshot_json).bind(plan.catalog_snapshot_hash).execute(&pool).await?;
    sqlx::query("UPDATE stage_executions SET stage_id=$1,stage_type='manual_gate',owner_agent='lead_orchestrator',status='failed',completed_at=started_at")
        .bind(GATE).execute(&pool).await?;
    let stage = side_effects::find_by_id(&pool, &effect).await?.unwrap().stage_execution_id;
    Ok((pool, effect, stage))
}

/// A refusal by the ledger names the effect and the next step, and nothing else.
#[tokio::test]
async fn proposal_078_a_refused_release_retry_names_the_effect_and_the_next_step() -> anyhow::Result<()> {
    for (status, reason, next) in [
        ("needs_reconciliation", "requires_effect_reconciliation", "effects.reconcile"),
        ("conflict", "requires_effect_reconciliation", "effects.reconcile"),
        ("reconciled", "effect_must_not_run_again", "runs.cancel"),
    ] {
        let tempdir = TempDir::new()?;
        let (pool, effect, stage) = seed_failed_versioned_gate(&tempdir, EffectKind::GitCommit).await?;
        sqlx::query("UPDATE side_effects SET status=$1").bind(status).execute(&pool).await?;
        let server = new_mcp_server(&pool);
        let reply = call_tool(&server, "stages.retry", json!({"stage_execution_id": stage, "caller_request_id": uuid::Uuid::new_v4()})).await?;
        assert_effect_refusal(reply, Some(&effect), reason, next, status);
        if status != "reconciled" {
            let run = side_effects::find_by_id(&pool, &effect).await?.unwrap().run_id;
            let reply = call_tool(&server, "runs.cancel", json!({"run_id": run, "caller_request_id": uuid::Uuid::new_v4()})).await?;
            assert_effect_refusal(reply, Some(&effect), reason, next, "cancel");
        }
    }
    Ok(())
}

/// The effect may belong to an earlier attempt. One release agent can never run
/// alone, whatever the ledger holds, so that refusal names no effect.
#[tokio::test]
async fn proposal_078_a_refused_release_retry_covers_earlier_attempts_and_single_agents() -> anyhow::Result<()> {
    let tempdir = TempDir::new()?;
    let (pool, effect, earlier) = seed_failed_versioned_gate(&tempdir, EffectKind::GitPush).await?;
    let first = stages::find_by_id(&pool, earlier).await?.unwrap();
    let latest = StageExecution { id: StageExecutionId::new(), started_at: Utc::now() + chrono::Duration::hours(1), attempt_number: 2, ..first };
    stages::insert(&pool, &latest).await?;
    let server = new_mcp_server(&pool);
    let retry = |agent: Option<String>| {
        let mut args = json!({"stage_execution_id": latest.id, "caller_request_id": uuid::Uuid::new_v4()});
        if let Some(agent) = agent {
            args["agent_execution_id"] = json!(agent);
        }
        call_tool(&server, "stages.retry", args)
    };
    assert_effect_refusal(retry(None).await?, Some(&effect), "requires_effect_reconciliation", "effects.reconcile", "earlier attempt");

    let agent = uuid::Uuid::new_v4().to_string();
    sqlx::query("INSERT INTO agent_executions(id,stage_execution_id,owner_id,agent_id,provider,status,started_at) VALUES ($1,$2,$3,'commit_and_push_to_github','native','failed',$4)")
        .bind(&agent).bind(latest.id.to_string()).bind(latest.id.to_string()).bind(Utc::now().to_rfc3339()).execute(&pool).await?;
    assert_effect_refusal(retry(Some(agent)).await?, None, "retry_whole_stage", "stages.retry", "single agent");
    assert_eq!(stages::list_by_run(&pool, latest.run_id).await?.len(), 2, "a refused retry starts nothing");
    Ok(())
}

/// The same for a `not_performed` that the ledger cannot accept.
#[tokio::test]
async fn proposal_078_a_refused_not_performed_names_the_effect_and_the_next_step() -> anyhow::Result<()> {
    const CLEAR: &str = "effects.clear_after_manual_verification";
    for tool in ["side_effects.force_reconcile", CLEAR, "effects.mark_conflict", "effects.mark_unrecoverable"] {
        let tempdir = TempDir::new()?;
        let (pool, effect) = seed_effect(&tempdir, EffectKind::GitCommit, None).await;
        let server = new_mcp_server(&pool);
        let reply = if tool == "side_effects.force_reconcile" {
            force_reconcile(&server, &effect, uuid::Uuid::new_v4(), NOT_PERFORMED).await?
        } else {
            decide(&server, tool, &effect, "not_performed").await?
        };
        assert_effect_refusal(reply, Some(&effect), "invalid_disposition", CLEAR, tool);
    }
    Ok(())
}

#[tokio::test]
async fn proposal_078_a_final_decision_cannot_be_replaced_by_not_performed() -> anyhow::Result<()> {
    for tool in ["side_effects.force_reconcile", "effects.clear_after_manual_verification"] {
        let tempdir = TempDir::new()?;
        let (pool, effect) = seed_native_effect(&tempdir, EffectKind::GitCommit).await?;
        let server = new_mcp_server(&pool);
        assert!(force_reconcile(&server, &effect, uuid::Uuid::new_v4(), FORCE_DECISION).await?.error.is_none());
        let reply = if tool == "side_effects.force_reconcile" {
            force_reconcile(&server, &effect, uuid::Uuid::new_v4(), NOT_PERFORMED).await?
        } else {
            decide(&server, tool, &effect, "not_performed").await?
        };
        assert_effect_refusal(reply, Some(&effect), "invalid_status_transition", "effects.inspect", tool);
        assert_eq!(side_effects::find_by_id(&pool, &effect).await?.unwrap().idempotency_key, "forge-release-v1:step");
    }
    Ok(())
}

/// A push and an upload have a receiver to check, whatever the operator says.
#[tokio::test]
async fn proposal_078_not_performed_for_a_delivery_asks_for_its_receiver() -> anyhow::Result<()> {
    for (kind, code) in [
        (EffectKind::GitPush, "GIT_PUSH_RECONCILIATION_REQUIRED"),
        (EffectKind::ConnectUpload, "CONNECT_UPLOAD_RECONCILIATION_REQUIRED"),
    ] {
        let tempdir = TempDir::new()?;
        let (pool, effect) = seed_native_effect(&tempdir, kind).await?;
        let refused = decide(&new_mcp_server(&pool), "effects.clear_after_manual_verification", &effect, "not_performed").await?.error.unwrap();
        assert_eq!(refused.message, code);
        assert_eq!(side_effects::find_by_id(&pool, &effect).await?.unwrap().status, SideEffectStatus::NeedsReconciliation);
    }
    Ok(())
}

fn assert_effect_refusal(reply: mcp_server::protocol::JsonRpcResponse, effect: Option<&SideEffectId>, reason: &str, next: &str, case: &str) {
    let error = reply.error.unwrap_or_else(|| panic!("{case}: must be refused"));
    let mut data = error.data.clone().unwrap_or_default();
    assert_eq!((error.code, error.message.as_str()), (-32009, "side_effect_not_reconcilable"), "{case}: {data}");
    data.as_object_mut().unwrap().remove("request_id");
    assert_eq!(data, json!({
        "code": "side_effect_not_reconcilable", "reason": reason, "effect_id": effect,
        "retry_forbidden": true, "recommended_mcp_tool": next
    }), "{case}");
}

async fn verify_native_force_denial(kind: EffectKind, expected_code: &str) -> anyhow::Result<()> {
    let tempdir = TempDir::new()?;
    let (pool, effect) = seed_effect(&tempdir, kind, None).await;
    set_versioned_api(&pool).await;
    let server = new_mcp_server(&pool);
    let error = force_reconcile(&server, &effect, uuid::Uuid::new_v4(), FORCE_DECISION)
        .await?
        .error
        .expect("generic force must defer to receiver verification");
    let detail = error.data.unwrap();
    assert_eq!(detail["code"], expected_code);
    assert_eq!(detail["recommended_mcp_tool"], "effects.clear_after_manual_verification");
    let denied: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM command_journal WHERE command_type='ForceReconcileSideEffect' AND result_status='failed'")
        .fetch_one(&pool).await?;
    assert_eq!(denied, 1, "the public endpoint must reach the durable operation");
    assert_eq!(side_effects::find_by_id(&pool, &effect).await?.unwrap().status, SideEffectStatus::NeedsReconciliation);
    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM side_effect_settlements").fetch_one(&pool).await?;
    assert_eq!(count, 0);
    Ok(())
}

async fn clear_through_mcp(
    server: &mcp_server::server::McpServer,
    principal: &Principal,
    params: &Value,
    key: &str,
) -> anyhow::Result<mcp_server::protocol::JsonRpcResponse> {
    let mut args = params.clone();
    args["idempotency_key"] = json!(key);
    let request = serde_json::from_value(json!({
        "jsonrpc": "2.0", "id": 1, "method": "tools/call",
        "params": {"name": "effects.clear_after_manual_verification", "arguments": args}
    }))?;
    Ok(server.handle_request(request, principal).await)
}

#[tokio::test]
async fn native_git_recovery_publishes_once_and_advances_original_invoke() -> anyhow::Result<()> {
    verify_native_git_recovery(false, false).await
}

#[tokio::test]
async fn native_git_recovery_reuses_manifest_from_bound_prior_execution() -> anyhow::Result<()> {
    verify_native_git_recovery(true, false).await
}

#[tokio::test]
#[ignore = "needs the versioned release fixtures and PostgreSQL gate fixes of P117"]
async fn native_git_recovery_replaces_an_interim_decision() -> anyhow::Result<()> {
    verify_native_git_recovery(false, true).await
}

/// `conflict` and `unrecoverable` are not final, so the verified receiver replaces them.
async fn clear_push_after_interim_decisions(pool: &sqlx::PgPool, effect: &SideEffectId, params: &Value) -> anyhow::Result<()> {
    use engine::release::git_recovery;

    sqlx::query("UPDATE side_effects SET status='needs_reconciliation' WHERE id=$1").bind(effect.as_ref()).execute(pool).await?;
    let server = new_mcp_server(pool);
    for (tool, value) in [("effects.mark_conflict", "conflict"), ("effects.mark_unrecoverable", "unrecoverable")] {
        let reply = decide(&server, tool, effect, value).await?;
        assert!(reply.error.is_none(), "{tool}: {:?}", reply.error);
    }
    let marked = side_effects::find_by_id(pool, effect).await?.unwrap();
    assert_eq!(marked.status, SideEffectStatus::Unrecoverable);

    let check = git_recovery::observe(pool, &marked).await;
    let (disposition, decision) = (params["disposition_id"].as_str().unwrap(), params["decision_json"].as_str().unwrap());
    let hash = db::evidence_spool::sha256_hex(decision.as_bytes());
    let mut tx = db::writer::begin_repository_transaction(pool, "test.release.recovery").await?;
    let (applied, _) = git_recovery::clear_tx(&mut tx, effect, &check, disposition, decision, &hash, "test").await?;
    assert!(applied);
    tx.commit().await?;
    assert_eq!(side_effects::find_by_id(pool, effect).await?.unwrap().status, SideEffectStatus::Reconciled);
    let settled: Vec<(String, String, bool)> = sqlx::query_as("SELECT disposition_id,settlement_status,receipt_artifact_id IS NOT NULL FROM side_effect_settlements WHERE side_effect_id=$1")
        .bind(effect.as_ref()).fetch_all(pool).await?;
    assert_eq!(settled, [(disposition.to_owned(), "reconciled".to_owned(), true)]);
    Ok(())
}

async fn verify_native_git_recovery(reused: bool, interim: bool) -> anyhow::Result<()> {
    use db::evidence_spool::sha256_hex;
    use std::process::Command;

    let tempdir = TempDir::new()?;
    let root = tempdir.path().canonicalize()?;
    let git = |args: &[&str]| -> anyhow::Result<String> {
        let o = Command::new("git").current_dir(&root).args(args).output()?;
        anyhow::ensure!(o.status.success(), "Git fixture setup failed");
        Ok(String::from_utf8(o.stdout)?.trim().to_owned())
    };
    git(&["init", "-q", "-b", "release/test"])?;
    git(&["-c", "user.name=Test", "-c", "user.email=test@local", "commit", "-q", "--allow-empty", "-m", "release"])?;
    git(&["init", "--bare", "-q", "receiver.git"])?;
    git(&["remote", "add", "origin", "receiver.git"])?;
    git(&["push", "-q", "origin", "release/test"])?;
    let commit = git(&["rev-parse", "HEAD"])?;
    let (pool, effect_id) = seed_effect(&tempdir, EffectKind::GitPush, None).await;
    let original = side_effects::find_by_id(&pool, &effect_id).await?.unwrap();
    let (run, stage) = (original.run_id.to_string(), original.stage_execution_id.to_string());
    let (agent, grant, now) = (uuid::Uuid::new_v4().to_string(), uuid::Uuid::new_v4().to_string(), Utc::now().to_rfc3339());
    sqlx::query("UPDATE runs SET status='waiting_approval',worktree_root=$1,target_branch='release/test',workflow_snapshot_json=$2")
        .bind(root.to_str()).bind(r#"{"workflow":{"execution":{"artifact_transport":"versioned_api"}}}"#).execute(&pool).await?;
    sqlx::query("UPDATE stage_executions SET stage_type='manual_gate',status='waiting_approval'").execute(&pool).await?;
    sqlx::query("INSERT INTO approvals(id,run_id,stage_id,decision,requested_at,decided_at) VALUES ($1,$2,'state_1','granted',$3,$4)")
        .bind(&grant).bind(&run).bind(&now).bind(&now).execute(&pool).await?;
    sqlx::query("UPDATE stage_executions SET status='running'").execute(&pool).await?;
    sqlx::query("INSERT INTO agent_executions(id,stage_execution_id,owner_id,agent_id,provider,started_at) VALUES ($1,$2,$3,'commit_and_push_to_github','native',$4)")
        .bind(&agent).bind(&stage).bind(&stage).bind(&now).execute(&pool).await?;
    let payload = json!({
        "run_id": run, "stage_execution_id": stage, "agent_id": "commit_and_push_to_github", "task_name": "commit_and_push",
        "workflow_data_plane": "forge_api_v1", "workflow_output_generation": 0, "workflow_output_execution": agent,
        "p058_claimed": {"agent_execution_id": agent}, "task_inputs": [],
        "task_outputs": ["release_manifest", "git_push_receipt"], "task_index": 0, "total_tasks": 2
    });
    sqlx::query("INSERT INTO work_items(id,kind,status,run_id,stage_id,payload_json,scheduled_at,created_at) VALUES ('invoke','invoke_agent','running',$1,'state_1',$2,$3,$4)")
        .bind(&run).bind(payload.to_string()).bind(&now).bind(&now).execute(&pool).await?;
    sqlx::query("INSERT INTO artifact_source_generation_claims(run_id,owner_id,stage_execution_id,agent_execution_id,source_work_item_id,created_at,updated_at) VALUES ($1,$2,$3,$4,'invoke',$5,$6)")
        .bind(&run).bind(&stage).bind(&stage).bind(&agent).bind(&now).bind(&now).execute(&pool).await?;

    let manifest_id = SideEffectId::new();
    let manifest = json!({
        "commit_sha": commit, "branch": "release/test", "remote": "origin", "commit_message": "release",
        "files_changed": 1, "insertions": 1, "deletions": 0, "timestamp": now
    }).to_string();
    let mut first = original.clone();
    first.id = manifest_id.clone();
    first.effect_kind = EffectKind::GitCommit;
    first.target_key = "private-commit".into();
    first.idempotency_key = "private-commit".into();
    let commit_request = json!([root, "release/test", "release", null]);
    first.request_fingerprint = sha256_hex(&serde_json::to_vec(&json!([commit_request, {}]))?);
    first.expected_evidence_json = Some(json!({"schema_version": "forge_release_effect_v1", "output_name": "release_manifest", "request": commit_request}).to_string());
    first.agent_execution_id = Some(agent.parse()?);
    if reused {
        let mut prior_stage = make_stage(StageExecutionId::new(), original.run_id);
        prior_stage.status = StageStatus::Failed;
        prior_stage.completed_at = Some(Utc::now());
        stages::insert(&pool, &prior_stage).await?;
        sqlx::query("UPDATE stage_executions SET rowid=(SELECT MIN(rowid)-1 FROM stage_executions) WHERE id=$1")
            .bind(prior_stage.id.to_string()).execute(&pool).await?;
        let prior_agent = domain::ids::AgentExecutionId::new();
        sqlx::query("INSERT INTO agent_executions(id,stage_execution_id,owner_id,agent_id,provider,status,started_at) VALUES ($1,$2,$3,'commit_and_push_to_github','native','completed',$4)")
            .bind(prior_agent.to_string()).bind(prior_stage.id.to_string()).bind(prior_stage.id.to_string()).bind(&now).execute(&pool).await?;
        first.stage_execution_id = prior_stage.id;
        first.agent_execution_id = Some(prior_agent);
    }
    first.status = SideEffectStatus::Settled;
    first.observed_evidence_summary_json = Some(json!({
        "schema_version": "forge_release_effect_v1", "run_id": run, "stage_execution_id": first.stage_execution_id,
        "agent_execution_id": first.agent_execution_id, "effect_id": manifest_id, "effect_kind": "git_commit",
        "fingerprint": first.request_fingerprint, "output_name": "release_manifest", "content": manifest,
        "sha256": sha256_hex(manifest.as_bytes()), "accepted_generation": null
    }).to_string());
    side_effects::insert(&pool, &first).await?;
    if reused {
        sqlx::query("INSERT INTO native_release_effect_basis(effect_id,original_inputs_json,first_effect_id) VALUES ($1,'[]',NULL),($2,'[]',$3)")
            .bind(manifest_id.as_ref()).bind(effect_id.as_ref()).bind(manifest_id.as_ref()).execute(&pool).await?;
    }
    let target = "refs/heads/release/test";
    let request = json!({
        "root": root, "branch": "release/test", "commit_sha": commit, "approval_id": grant, "generation": 0,
        "receiver_sha256": sha256_hex(root.join("receiver.git").to_str().unwrap().as_bytes()), "manifest_effect_id": manifest_id
    });
    let key = format!("forge-release-v1:{}", sha256_hex(&serde_json::to_vec(&json!([run, "state_1", "git_push", target]))?));
    let fingerprint = sha256_hex(&serde_json::to_vec(&json!([request, {}]))?);
    let intent = json!({"schema_version": "forge_release_effect_v1", "output_name": "git_push_receipt", "request": request});
    sqlx::query("UPDATE side_effects SET status='executing',target_key=$1,idempotency_key=$2,request_fingerprint=$3,expected_evidence_json=$4,agent_execution_id=$5,external_write_started_at=$6,owner_instance_id='crashed',lease_expires_at='2000-01-01T00:00:00Z',observed_evidence_summary_json=NULL WHERE id=$7")
        .bind(target).bind(key).bind(fingerprint).bind(intent.to_string()).bind(&agent).bind(&now).bind(effect_id.as_ref()).execute(&pool).await?;
    sqlx::query("INSERT INTO side_effect_attempts(id,side_effect_id,attempt_number,attempt_kind,owner_instance_id,started_at) VALUES ($1,$2,1,'initial','crashed',$3)")
        .bind(uuid::Uuid::new_v4().to_string()).bind(effect_id.as_ref()).bind(&now).execute(&pool).await?;
    assert_eq!(db::repos::work_items::requeue_running_invoke_agent_on_startup(&pool, Utc::now(), "test restart").await?, 0);
    let params = json!({"effect_id": effect_id, "disposition_id": uuid::Uuid::new_v4(), "decision_json": json!({
        "schema_version": "side_effect_decision_v1", "decision": "manual_verified", "effect_id": effect_id,
        "operator_notes": "Confirmed exact Git ref", "verified_commit": commit, "verified_ref": target
    }).to_string()});
    if interim {
        return clear_push_after_interim_decisions(&pool, &effect_id, &params).await;
    }
    let principal = op_principal();
    let provisional = tools::effects::handle_effects_reconcile(&pool, &json!({"effect_id": manifest_id}), &principal).await?;
    assert_eq!(provisional["report_details"]["receipt"]["sha256"], sha256_hex(manifest.as_bytes()));
    assert!(provisional["report_details"]["receipt"]["generation"].is_null());
    let accepted: i64 = sqlx::query_scalar("SELECT count(*) FROM review_source_release_admissions a,forge.entries(a.sources_json) s WHERE a.run_id=$1 AND forge.field(s.value,'$.source.name')='release_manifest'")
        .bind(&run).fetch_one(&pool).await?;
    assert_eq!(accepted, 0);
    let read = tools::effects::handle_effects_reconcile(&pool, &params, &op_principal()).await?;
    assert_eq!(read["report_details"]["receiver_verification"]["status"], "verified");
    let reject = crate::pg_fixture::WriteProbe::install(&pool, "publication_guards", "INSERT", "NEW.relation='record_side_effect_settlements'", "RAISE EXCEPTION 'test rollback'").await?;
    assert!(tools::effects::handle_effects_clear_after_manual_verification(&pool, &params, &principal).await.is_err());
    let partial: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM workflow_output_versions").fetch_one(&pool).await?;
    assert_eq!(partial, 0);
    assert_eq!(side_effects::find_by_id(&pool, &effect_id).await?.unwrap().status, SideEffectStatus::Executing);
    reject.remove().await?;
    let mut principal = principal;
    principal.tool_capabilities.insert(CapabilityToolId::EffectsClearAfterManualVerification);
    let server = new_mcp_server(&pool).with_boundary_policy(Arc::new(
        auth::boundary::BoundaryPolicy::from_embedded_with_mode(auth::boundary::PolicyMode::Enforce).map_err(anyhow::Error::msg)?,
    ));
    let deny = |name: &str| db::repos::review_source_access::PolicyRule {
        recipient: db::repos::review_source_access::Recipient::Principal { run_id: original.run_id, principal_id: principal.id.clone() },
        source_name: name.into(), allowed: false,
    };
    let key = uuid::Uuid::now_v7().to_string();
    let mut revision = 0;
    for name in ["git_push_receipt", "input.idea"] {
        revision = db::repos::review_source_access::configure(&pool, original.run_id, revision, &[deny(name)]).await?;
        let denied = clear_through_mcp(&server, &principal, &params, &key).await?;
        assert_eq!(denied.error.expect("fresh clear requires receipt authority").data.unwrap()["code"], "not_found");
        for count in [
            sqlx::query_scalar::<_, i64>("SELECT count(*) FROM workflow_output_versions").fetch_one(&pool).await?,
            sqlx::query_scalar::<_, i64>("SELECT count(*) FROM side_effect_settlements").fetch_one(&pool).await?,
            sqlx::query_scalar::<_, i64>("SELECT count(*) FROM mcp_command_idempotency WHERE idempotency_key=$1").bind(&key).fetch_one(&pool).await?,
            sqlx::query_scalar::<_, i64>("SELECT count(*) FROM command_journal WHERE mcp_idempotency_key=$1").bind(&key).fetch_one(&pool).await?,
        ] {
            assert_eq!(count, 0);
        }
    }
    revision = db::repos::review_source_access::configure(&pool, original.run_id, revision, &[]).await?;
    let clear = || tools::effects::handle_effects_clear_after_manual_verification(&pool, &params, &principal);
    let (one, two) = tokio::try_join!(clear(), clear())?;
    assert_eq!(one["receipt"], two["receipt"]);
    assert_eq!(one["receipt"]["generation"], 1);
    assert_eq!(sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM workflow_output_versions").fetch_one(&pool).await?, 2);
    assert_eq!(sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM side_effect_settlements s JOIN artifacts a ON a.id=s.receipt_artifact_id WHERE a.name='git_push_receipt' AND s.settlement_attempt_id IS NOT NULL").fetch_one(&pool).await?, 1);
    assert_eq!(sqlx::query_scalar::<_, String>("SELECT status FROM work_items WHERE id='invoke'").fetch_one(&pool).await?, "completed");
    assert_eq!(sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM work_items WHERE kind='advance_run' AND status='pending'").fetch_one(&pool).await?, 1);
    std::fs::rename(root.join("receiver.git"), root.join("offline.git"))?;
    assert_eq!(clear().await?["receipt"], one["receipt"]);
    let first = clear_through_mcp(&server, &principal, &params, &key).await?;
    assert!(first.error.is_none(), "{:?}", first.error);
    let result = first.result.unwrap();
    let saved: Value = serde_json::from_str(result["content"][0]["text"].as_str().unwrap())?;
    assert_eq!(saved["receipt"], one["receipt"]);
    let replay = clear_through_mcp(&server, &principal, &params, &key).await?.result.unwrap();
    assert_eq!(replay["_idempotency"], "duplicate_ok");
    assert_eq!(replay["content"], result["content"]);
    for name in ["git_push_receipt", "input.idea"] {
        revision = db::repos::review_source_access::configure(&pool, original.run_id, revision, &[deny(name)]).await?;
        for next_key in [key.clone(), uuid::Uuid::now_v7().to_string()] {
            let response = clear_through_mcp(&server, &principal, &params, &next_key).await?;
            assert!(response.result.is_none());
            assert_eq!(response.error.unwrap().data.unwrap()["code"], "not_found");
        }
        assert!(tools::effects::handle_effects_inspect(&pool, &params, &principal).await.is_err());
        assert!(tools::effects::handle_effects_reconcile(&pool, &params, &principal).await.is_err());
    }
    db::repos::review_source_access::configure(&pool, original.run_id, revision, &[]).await?;
    assert_eq!(clear_through_mcp(&server, &principal, &params, &key).await?.result.unwrap()["content"], result["content"]);
    Ok(())
}

#[path = "../../engine/tests/support/versioned_release_pairs.rs"]
mod versioned_release_pairs;
#[path = "proposal_078_effects_tools/paired_manifest.rs"]
mod paired_manifest;

// The frozen upgrade gate exercises the original pre-116 input files.

#[cfg(test)]
mod pg_fixture {
    include!(concat!(env!("CARGO_MANIFEST_DIR"), "/../db/src/test_postgres.rs"));
}
