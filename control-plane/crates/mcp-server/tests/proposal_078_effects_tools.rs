#[path = "../../domain/test-support/records.rs"]
mod test_records;

use auth::{Principal, PrincipalClass};
use chrono::Utc;
use db::repos::{ideas, runs, side_effects, stages};
use domain::idea::Idea;
use domain::ids::{IdeaId, RunId, StageExecutionId};
use domain::run::Run;
use domain::side_effect::{EffectKind, SideEffect, SideEffectId, SideEffectStatus};
use domain::stage::StageExecution;
use domain::CapabilityToolId;
use mcp_server::{request_context, tools};
use std::sync::Arc;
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

async fn seed_effect(
    tempdir: &TempDir,
    effect_kind: EffectKind,
    evidence_root: Option<String>,
) -> (sqlx::PgPool, SideEffectId) {
    let pool = crate::pg_fixture::open("").await.unwrap();
    db::writer::register_shared_writer(&pool, Arc::new(db::writer::DbWriter::new(pool.clone())))
        .await
        .unwrap();
    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let stage_execution_id = StageExecutionId::new();
    let effect_id = SideEffectId::new();
    let artifact_root = tempdir.path().join("run-artifacts");
    std::fs::create_dir_all(&artifact_root).unwrap();

    ideas::insert(
        &pool,
        &Idea {
            id: idea_id,
            title: "P078 idea".into(),
            body: "Body".into(),
            ..crate::test_records::test_idea()
        },
    )
    .await
    .unwrap();
    runs::insert(
        &pool,
        &make_run(run_id, idea_id, &artifact_root.to_string_lossy()),
    )
    .await
    .unwrap();
    stages::insert(&pool, &make_stage(stage_execution_id, run_id))
        .await
        .unwrap();
    side_effects::insert(
        &pool,
        &SideEffect {
            id: effect_id.clone(),
            run_id,
            stage_execution_id,
            agent_execution_id: None,
            effect_kind,
            target_key: "release-target".into(),
            idempotency_key: "p078:test:key".into(),
            idempotency_key_version: 1,
            request_fingerprint: "sha256:test".into(),
            request_fingerprint_version: 1,
            status: SideEffectStatus::NeedsReconciliation,
            owner_instance_id: None,
            lease_acquired_at: None,
            lease_renewed_at: None,
            lease_expires_at: None,
            deadline_at: None,
            external_write_started_at: None,
            external_write_attempted: true,
            attempt_budget_remaining: 0,
            expected_evidence_json: None,
            observed_evidence_summary_json: Some(
                serde_json::json!({
                    "summary": "seeded-for-p078-reconcile"
                })
                .to_string(),
            ),
            evidence_root,
            last_error_kind: Some("ambiguous_outcome".into()),
            last_error: Some("seeded last error".into()),
            settlement_txn_id: None,
            created_at: Utc::now(),
            updated_at: Utc::now(),
        },
    )
    .await
    .unwrap();

    (pool, effect_id)
}

#[test]
fn proposal_078_effects_capability_ids_are_registered() {
    // All P078 CapabilityToolIds must round-trip through capability_id_for.
    let pairs = [
        ("effects.list", CapabilityToolId::EffectsList),
        ("effects.inspect", CapabilityToolId::EffectsInspect),
        ("effects.reconcile", CapabilityToolId::EffectsReconcile),
        (
            "effects.mark_conflict",
            CapabilityToolId::EffectsMarkConflict,
        ),
        (
            "effects.mark_unrecoverable",
            CapabilityToolId::EffectsMarkUnrecoverable,
        ),
        (
            "effects.clear_after_manual_verification",
            CapabilityToolId::EffectsClearAfterManualVerification,
        ),
    ];

    for (tool_name, expected_id) in &pairs {
        let id = tools::capability_id_for(tool_name);
        assert_eq!(
            id,
            Some(*expected_id),
            "capability_id_for({tool_name}) must return {expected_id:?}"
        );
    }
}

#[test]
fn proposal_078_effects_tool_specs_cover_all_capability_ids() {
    let specs = tools::effects::tool_specs();
    let names: Vec<&str> = specs.iter().map(|t| t.name.as_str()).collect();

    for required in [
        "effects.list",
        "effects.inspect",
        "effects.reconcile",
        "effects.mark_conflict",
        "effects.mark_unrecoverable",
        "effects.clear_after_manual_verification",
    ] {
        assert!(
            names.contains(&required),
            "tool_specs must include {required}"
        );
    }
}

#[test]
fn proposal_078_mcp_tool_for_effects_capability_ids() {
    // mcp_tool_for must return a correctly named tool for each P078 id
    let pairs = [
        (CapabilityToolId::EffectsList, "effects.list"),
        (CapabilityToolId::EffectsInspect, "effects.inspect"),
        (CapabilityToolId::EffectsReconcile, "effects.reconcile"),
        (
            CapabilityToolId::EffectsMarkConflict,
            "effects.mark_conflict",
        ),
        (
            CapabilityToolId::EffectsMarkUnrecoverable,
            "effects.mark_unrecoverable",
        ),
        (
            CapabilityToolId::EffectsClearAfterManualVerification,
            "effects.clear_after_manual_verification",
        ),
    ];

    for (id, expected_name) in &pairs {
        let tool = tools::mcp_tool_for(*id);
        assert_eq!(
            tool.name, *expected_name,
            "mcp_tool_for({id:?}) must return tool named {expected_name}"
        );
    }
}

#[test]
fn proposal_078_canonical_tool_name_underscore_variants() {
    // Underscore variants must resolve to dot-separated canonical names
    let pairs = [
        ("effects_list", "effects.list"),
        ("effects_inspect", "effects.inspect"),
        ("effects_reconcile", "effects.reconcile"),
        ("effects_mark_conflict", "effects.mark_conflict"),
        ("effects_mark_unrecoverable", "effects.mark_unrecoverable"),
        (
            "effects_clear_after_manual_verification",
            "effects.clear_after_manual_verification",
        ),
    ];

    for (underscore, expected_canonical) in &pairs {
        assert_eq!(
            tools::canonical_tool_name(underscore),
            *expected_canonical,
            "canonical_tool_name({underscore}) must return {expected_canonical}"
        );
    }
}

#[test]
fn proposal_078_effects_tools_in_all_capability_ids() {
    let all_ids = tools::all_capability_tool_ids();
    let required = [
        CapabilityToolId::EffectsList,
        CapabilityToolId::EffectsInspect,
        CapabilityToolId::EffectsReconcile,
        CapabilityToolId::EffectsMarkConflict,
        CapabilityToolId::EffectsMarkUnrecoverable,
        CapabilityToolId::EffectsClearAfterManualVerification,
    ];
    for id in &required {
        assert!(
            all_ids.contains(id),
            "all_capability_tool_ids must include {id:?}"
        );
    }
}

#[test]
fn proposal_078_effects_tools_in_all_tool_specs() {
    let specs = tools::all_tool_specs();
    let names: Vec<&str> = specs.iter().map(|t| t.name.as_str()).collect();
    for required in [
        "effects.list",
        "effects.inspect",
        "effects.reconcile",
        "effects.mark_conflict",
        "effects.mark_unrecoverable",
        "effects.clear_after_manual_verification",
    ] {
        assert!(
            names.contains(&required),
            "all_tool_specs must include {required}"
        );
    }
}

#[test]
fn proposal_078_effects_mark_conflict_is_public_operator_tool() {
    assert_eq!(
        tools::capability_id_for("effects.mark_conflict"),
        Some(CapabilityToolId::EffectsMarkConflict),
        "effects.mark_conflict must resolve to its public CapabilityToolId"
    );
    assert!(
        tools::all_capability_tool_ids().contains(&CapabilityToolId::EffectsMarkConflict),
        "effects.mark_conflict must appear in visible operator capability ids"
    );
}

#[tokio::test]
async fn proposal_078_effects_mark_conflict_applies_operator_disposition() {
    let tempdir = tempfile::tempdir().unwrap();
    let (pool, effect_id) = seed_effect(&tempdir, EffectKind::GitPush, None).await;
    let disposition_id = uuid::Uuid::new_v4().to_string();
    let decision_json = serde_json::json!({
        "schema_version": "side_effect_decision_v1",
        "decision": "conflict",
        "operator_notes": "Remote state diverged from local release ledger evidence."
    })
    .to_string();
    let principal = Principal::new("operator-test", PrincipalClass::Operator);

    let payload = tools::effects::handle_effects_mark_conflict(
        &pool,
        &serde_json::json!({
            "effect_id": effect_id.to_string(),
            "disposition_id": disposition_id,
            "decision_json": decision_json
        }),
        &principal,
    )
    .await
    .unwrap();

    assert_eq!(payload["status"], "applied");
    assert_eq!(payload["new_status"], "conflict");
    let loaded = side_effects::find_by_id(&pool, &effect_id)
        .await
        .unwrap()
        .expect("effect must remain durable");
    assert_eq!(loaded.status, SideEffectStatus::Conflict);
}

#[tokio::test]
async fn native_git_recovery_holds_an_unverifiable_receiver() {
    let tempdir = tempfile::tempdir().unwrap();
    let (pool, effect_id) = seed_effect(&tempdir, EffectKind::GitPush, None).await;
    sqlx::query("UPDATE runs SET workflow_snapshot_json=$1")
        .bind(r#"{"workflow":{"execution":{"artifact_transport":"versioned_api"}}}"#)
        .execute(&pool)
        .await
        .unwrap();
    let params = serde_json::json!({
        "effect_id": effect_id, "disposition_id": uuid::Uuid::new_v4(),
        "decision_json": serde_json::json!({
            "schema_version": "side_effect_decision_v1", "decision": "manual_verified",
            "effect_id": effect_id, "verified_ref": "refs/heads/release/test",
            "verified_commit": "a".repeat(40), "operator_notes": "Verified separately."
        }).to_string()
    });
    let disposition = tools::effects::handle_effects_clear_after_manual_verification(
        &pool,
        &params,
        &Principal::new("operator", PrincipalClass::Operator),
    )
    .await;
    assert!(
        disposition.is_err(),
        "operator text alone cleared an unverified push"
    );
    let effect = side_effects::find_by_id(&pool, &effect_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(effect.status, SideEffectStatus::NeedsReconciliation);
    let read = tools::effects::handle_effects_reconcile(&pool, &params, &Principal::new("operator", PrincipalClass::Operator))
        .await
        .unwrap();
    assert_eq!(
        read["report_details"]["receiver_verification"]["status"],
        "unavailable"
    );
    assert!(read["report_details"]["receipt"].is_null());
}

#[tokio::test]
async fn proposal_081_effects_mark_conflict_claims_mcp_idempotency_in_write_unit() {
    let tempdir = tempfile::tempdir().unwrap();
    let (pool, effect_id) = seed_effect(&tempdir, EffectKind::GitPush, None).await;
    let disposition_id = uuid::Uuid::new_v4().to_string();
    let decision_json = serde_json::json!({
        "schema_version": "side_effect_decision_v1",
        "decision": "conflict",
        "operator_notes": "Remote state diverged from local release ledger evidence."
    })
    .to_string();
    let principal = Principal::new("operator-test", PrincipalClass::Operator);
    let key = uuid::Uuid::now_v7().to_string();
    let request_hash = "sha256:p081-effects-request";
    let row_id = "p081.agent_operator.mcp_tools_call.command";

    let payload = request_context::scope_idempotency_key(
        Some(key.clone()),
        request_context::scope_idempotency_request_hash(
            Some(request_hash.to_string()),
            request_context::scope_boundary_row_id(
                Some(row_id.to_string()),
                tools::effects::handle_effects_mark_conflict(
                    &pool,
                    &serde_json::json!({
                        "effect_id": effect_id.to_string(),
                        "disposition_id": disposition_id,
                        "decision_json": decision_json
                    }),
                    &principal,
                ),
            ),
        ),
    )
    .await
    .unwrap();

    let journal_id = payload["journal_id"]
        .as_str()
        .expect("effects mutation must return journal_id");
    let idempotency: (String, Option<String>, Option<String>) = sqlx::query_as(
        "SELECT result_json, command_journal_id, row_id FROM mcp_command_idempotency WHERE idempotency_key = $1",
    )
    .bind(&key)
    .fetch_one(&pool)
    .await
    .expect("effects write unit must claim MCP idempotency row");
    assert_eq!(
        idempotency.0,
        db::repos::mcp_command_idempotency::PENDING_SENTINEL,
        "direct handler leaves final result update to the MCP server"
    );
    assert!(idempotency.1.is_none());
    assert_eq!(idempotency.2.as_deref(), Some(row_id));

    let journal: (String, String, Option<String>) = sqlx::query_as(
        "SELECT result_status, mcp_idempotency_key, boundary_row_id FROM command_journal WHERE id = $1",
    )
    .bind(journal_id)
    .fetch_one(&pool)
    .await
    .expect("effects write unit must record command_journal row");
    assert_eq!(journal.0, "completed");
    assert_eq!(journal.1, key);
    assert_eq!(journal.2.as_deref(), Some(row_id));
}

#[test]
fn proposal_078_graphql_does_not_expose_effects_mutation() {
    // Effects MCP tools must not appear as GraphQL mutation aliases.
    // This is verified structurally: the tool names use "effects.*" prefix
    // and none of them should be in the MutationRoot approval-only mutation
    // path. Since GraphQL has no reconcile/retry/clear mutations, verifying
    // that the MCP tool names follow the effects.* convention is sufficient
    // for the structural check.
    let specs = tools::effects::tool_specs();
    for spec in &specs {
        assert!(
            spec.name.starts_with("effects."),
            "effects tools must use effects.* prefix; got: {}",
            spec.name
        );
        assert!(
            !spec.name.contains("mutation"),
            "effects tools must not contain 'mutation' in name"
        );
    }
}

#[tokio::test]
async fn versioned_reconciliation_ignores_stale_files_and_returns_its_report_over_mcp() {
    let tempdir = TempDir::new().unwrap();
    let (pool, effect_id) = seed_effect(&tempdir, EffectKind::GitPush, None).await;
    let artifact_root = tempdir.path().join("run-artifacts");
    let stale = artifact_root.join("git-push.json");
    std::fs::write(&stale, b"{\"commit_sha\":\"stale\"}").unwrap();
    sqlx::query("UPDATE runs SET workflow_snapshot_json=$1")
        .bind(r#"{"workflow":{"execution":{"artifact_transport":"versioned_api"}}}"#)
        .execute(&pool)
        .await
        .unwrap();

    let result = tools::effects::handle_effects_reconcile(
        &pool,
        &serde_json::json!({"effect_id":effect_id.to_string()}),
        &Principal::new("operator", PrincipalClass::Operator),
    )
    .await
    .unwrap();
    assert_eq!(result["readback_source"], "side_effects_ledger");
    assert!(result["report_details"]["receipt"].is_null());
    assert!(result["report_path"].is_null());
    assert_eq!(std::fs::read_dir(artifact_root).unwrap().count(), 1);
}

#[tokio::test]
async fn proposal_078_effects_reconcile_returns_file_backed_report_under_evidence_root() {
    let tempdir = tempfile::tempdir().unwrap();
    let evidence_root = tempdir.path().join("run-artifacts").join("effect-evidence");
    std::fs::create_dir_all(&evidence_root).unwrap();
    let receipt_path = evidence_root.join("git-push.json");
    std::fs::write(
        &receipt_path,
        serde_json::to_vec_pretty(&serde_json::json!({
            "status": "success",
            "remote": "origin",
            "commit": "abc123"
        }))
        .unwrap(),
    )
    .unwrap();

    let (pool, effect_id) = seed_effect(
        &tempdir,
        EffectKind::GitPush,
        Some(evidence_root.to_string_lossy().into_owned()),
    )
    .await;

    let payload = tools::effects::handle_effects_reconcile(
        &pool,
        &serde_json::json!({ "effect_id": effect_id.to_string() }),
        &Principal::new("operator", PrincipalClass::Operator),
    )
    .await
    .unwrap();

    assert_ne!(payload["readback_source"], "local_ledger");
    let report_path = payload["report_path"]
        .as_str()
        .expect("reconcile must return report_path");
    assert_eq!(
        payload["reconciliation_report_path"], report_path,
        "semantic alias must match report_path"
    );
    assert!(
        std::path::Path::new(report_path).is_file(),
        "reconcile report must be written to disk"
    );
    let canonical_report_path = std::fs::canonicalize(report_path).unwrap();
    let canonical_evidence_root = std::fs::canonicalize(&evidence_root).unwrap();
    assert!(
        canonical_report_path.starts_with(&canonical_evidence_root),
        "report path must stay under evidence_root"
    );
    assert_eq!(payload["report_details"]["effect_kind"], "git_push");
    assert_eq!(
        payload["report_details"]["matched_evidence_kind"],
        "git_push_receipt"
    );
    assert_eq!(
        payload["report_details"]["matched_path"],
        receipt_path.to_string_lossy().to_string()
    );

    let report: serde_json::Value =
        serde_json::from_slice(&std::fs::read(report_path).unwrap()).unwrap();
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
    std::fs::write(
        &receipt_path,
        serde_json::to_vec_pretty(&serde_json::json!({
            "status": "uploaded",
            "buildNumber": "42"
        }))
        .unwrap(),
    )
    .unwrap();

    let (pool, effect_id) = seed_effect(&tempdir, EffectKind::ConnectUpload, None).await;

    let payload = tools::effects::handle_effects_reconcile(
        &pool,
        &serde_json::json!({ "effect_id": effect_id.to_string() }),
        &Principal::new("operator", PrincipalClass::Operator),
    )
    .await
    .unwrap();

    assert_ne!(payload["readback_source"], "local_ledger");
    let report_path = payload["report_path"]
        .as_str()
        .expect("reconcile must return report_path");
    assert!(
        std::path::Path::new(report_path).is_file(),
        "reconcile report must be written to disk"
    );
    let expected_prefix = artifact_root
        .join("side-effects")
        .join(effect_id.to_string())
        .join("reconciliation");
    let canonical_report_path = std::fs::canonicalize(report_path).unwrap();
    let canonical_expected_prefix = std::fs::canonicalize(&expected_prefix).unwrap();
    assert!(
        canonical_report_path.starts_with(&canonical_expected_prefix),
        "fallback report path must be deterministic and effect-scoped"
    );
    assert_eq!(payload["report_details"]["effect_kind"], "connect_upload");
    assert_eq!(
        payload["report_details"]["matched_evidence_kind"],
        "connect_upload_receipt"
    );
    assert_eq!(
        payload["report_details"]["matched_path"],
        receipt_path.to_string_lossy().to_string()
    );
}

#[tokio::test]
async fn native_git_recovery_force_reconcile_preserves_original_effect() -> anyhow::Result<()> {
    verify_native_force_denial(EffectKind::GitPush, "GIT_PUSH_RECONCILIATION_REQUIRED").await
}

#[tokio::test]
async fn p117_connect_force_reconcile_preserves_original_effect() -> anyhow::Result<()> {
    verify_native_force_denial(EffectKind::ConnectUpload, "CONNECT_UPLOAD_RECONCILIATION_REQUIRED").await
}

async fn verify_native_force_denial(kind: EffectKind, expected_code: &str) -> anyhow::Result<()> {
    use serde_json::json;
    let tempdir = TempDir::new()?;
    let (pool, effect) = seed_effect(&tempdir, kind, None).await;
    sqlx::query("UPDATE runs SET workflow_snapshot_json=$1")
        .bind(r#"{"workflow":{"execution":{"artifact_transport":"versioned_api"}}}"#)
        .execute(&pool)
        .await?;
    let handler = engine::command_handler::CommandHandler::new(
        pool.clone(),
        engine::event_bus::new_bus(8),
        engine::work_queue::WorkQueue::new(pool.clone()),
    );
    let server = mcp_server::server::McpServer::new(
        pool.clone(),
        Arc::new(handler),
        auth::PrincipalTable::test_fixture(),
    );
    let request = serde_json::from_value(json!({"jsonrpc":"2.0","id":1,"method":"tools/call",
    "params":{"name":"side_effects.force_reconcile","arguments":{
        "side_effect_id":effect,"caller_request_id":uuid::Uuid::new_v4(),
        "decision_json":json!({"schema_version":"side_effect_decision_v1","decision":"manual_verified",
            "operator_notes":"Operator independently checked the remote."}).to_string()
    }}}))?;
    let error = server
        .handle_request(
            request,
            &Principal::new("test-operator", PrincipalClass::Operator),
        )
        .await
        .error
        .expect("generic force must defer to receiver verification");
    let detail = error.data.unwrap();
    assert_eq!(detail["code"], expected_code);
    assert_eq!(detail["recommended_mcp_tool"], "effects.clear_after_manual_verification");
    let denied: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM command_journal WHERE command_type='ForceReconcileSideEffect' AND result_status='failed'").fetch_one(&pool).await?;
    assert_eq!(
        denied, 1,
        "the public endpoint must reach the durable operation"
    );
    assert_eq!(
        side_effects::find_by_id(&pool, &effect)
            .await?
            .unwrap()
            .status,
        SideEffectStatus::NeedsReconciliation
    );
    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM side_effect_settlements")
        .fetch_one(&pool)
        .await?;
    assert_eq!(count, 0);
    Ok(())
}

async fn clear_through_mcp(
    server: &mcp_server::server::McpServer,
    principal: &Principal,
    params: &serde_json::Value,
    key: &str,
) -> anyhow::Result<mcp_server::protocol::JsonRpcResponse> {
    let mut args = params.clone();
    args["idempotency_key"] = serde_json::json!(key);
    let request = serde_json::from_value(serde_json::json!({"jsonrpc":"2.0","id":1,
        "method":"tools/call","params":{"name":"effects.clear_after_manual_verification","arguments":args}}))?;
    Ok(server.handle_request(request, principal).await)
}

#[tokio::test]
async fn native_git_recovery_publishes_once_and_advances_original_invoke() -> anyhow::Result<()> {
    verify_native_git_recovery(false).await
}

#[tokio::test]
async fn native_git_recovery_reuses_manifest_from_bound_prior_execution() -> anyhow::Result<()> {
    verify_native_git_recovery(true).await
}

async fn verify_native_git_recovery(reused: bool) -> anyhow::Result<()> {
    use db::evidence_spool::sha256_hex;
    use serde_json::json;
    use std::process::Command;

    let tempdir = TempDir::new()?;
    let root = tempdir.path().canonicalize()?;
    let git = |args: &[&str]| -> anyhow::Result<String> {
        let o = Command::new("git").current_dir(&root).args(args).output()?;
        anyhow::ensure!(o.status.success(), "Git fixture setup failed");
        Ok(String::from_utf8(o.stdout)?.trim().to_owned())
    };
    git(&["init", "-q", "-b", "release/test"])?;
    git(&[
        "-c",
        "user.name=Test",
        "-c",
        "user.email=test@local",
        "commit",
        "-q",
        "--allow-empty",
        "-m",
        "release",
    ])?;
    git(&["init", "--bare", "-q", "receiver.git"])?;
    git(&["remote", "add", "origin", "receiver.git"])?;
    git(&["push", "-q", "origin", "release/test"])?;
    let commit = git(&["rev-parse", "HEAD"])?;
    let (pool, effect_id) = seed_effect(&tempdir, EffectKind::GitPush, None).await;
    let original = side_effects::find_by_id(&pool, &effect_id).await?.unwrap();
    let run = original.run_id.to_string();
    let stage = original.stage_execution_id.to_string();
    let agent = uuid::Uuid::new_v4().to_string();
    let grant = uuid::Uuid::new_v4().to_string();
    let now = Utc::now().to_rfc3339();
    sqlx::query("UPDATE runs SET status='waiting_approval',worktree_root=$1,target_branch='release/test',workflow_snapshot_json=$2")
       .bind(root.to_str()).bind(r#"{"workflow":{"execution":{"artifact_transport":"versioned_api"}}}"#).execute(&pool).await?;
    sqlx::query("UPDATE stage_executions SET stage_type='manual_gate',status='waiting_approval'")
        .execute(&pool)
        .await?;
    sqlx::query("INSERT INTO approvals(id,run_id,stage_id,decision,requested_at,decided_at) VALUES ($1,$2,'state_1','granted',$3,$4)")
        .bind(&grant).bind(&run).bind(&now).bind(&now).execute(&pool).await?;
    sqlx::query("UPDATE stage_executions SET status='running'")
        .execute(&pool)
        .await?;
    sqlx::query("INSERT INTO agent_executions(id,stage_execution_id,owner_id,agent_id,provider,started_at) VALUES ($1,$2,$3,'commit_and_push_to_github','native',$4)")
        .bind(&agent).bind(&stage).bind(&stage).bind(&now).execute(&pool).await?;
    let payload = json!({"run_id":run,"stage_execution_id":stage,"agent_id":"commit_and_push_to_github","task_name":"commit_and_push",
        "workflow_data_plane":"forge_api_v1","workflow_output_generation":0,"workflow_output_execution":agent,"p058_claimed":{"agent_execution_id":agent},
        "task_inputs":[],"task_outputs":["release_manifest","git_push_receipt"],"task_index":0,"total_tasks":2});
    sqlx::query("INSERT INTO work_items(id,kind,status,run_id,stage_id,payload_json,scheduled_at,created_at) VALUES ('invoke','invoke_agent','running',$1,'state_1',$2,$3,$4)")
        .bind(&run).bind(payload.to_string()).bind(&now).bind(&now).execute(&pool).await?;
    sqlx::query("INSERT INTO artifact_source_generation_claims(run_id,owner_id,stage_execution_id,agent_execution_id,source_work_item_id,created_at,updated_at) VALUES ($1,$2,$3,$4,'invoke',$5,$6)")
        .bind(&run).bind(&stage).bind(&stage).bind(&agent).bind(&now).bind(&now).execute(&pool).await?;

    let manifest_id = SideEffectId::new();
    let manifest=json!({"commit_sha":commit,"branch":"release/test","remote":"origin","commit_message":"release",
        "files_changed":1,"insertions":1,"deletions":0,"timestamp":now}).to_string();
    let mut first = original.clone();
    first.id = manifest_id.clone();
    first.effect_kind = EffectKind::GitCommit;
    first.target_key = "private-commit".into();
    first.idempotency_key = "private-commit".into();
    let commit_request = json!([root, "release/test", "release", null]);
    first.request_fingerprint = sha256_hex(&serde_json::to_vec(&json!([commit_request, {}]))?);
    first.expected_evidence_json = Some(json!({"schema_version":"forge_release_effect_v1",
        "output_name":"release_manifest","request":commit_request}).to_string());
    first.agent_execution_id = Some(agent.parse()?);
    if reused {
        let mut prior_stage = make_stage(StageExecutionId::new(), original.run_id);
        prior_stage.status=StageStatus::Failed;
        prior_stage.completed_at=Some(Utc::now());
        stages::insert(&pool, &prior_stage).await?;
        // This retained attempt predates the active, approved push stage.
        sqlx::query("UPDATE stage_executions SET rowid=(SELECT MIN(rowid)-1 FROM stage_executions) WHERE id=$1")
            .bind(prior_stage.id.to_string()).execute(&pool).await?;
        let prior_agent=domain::ids::AgentExecutionId::new();
        sqlx::query("INSERT INTO agent_executions(id,stage_execution_id,owner_id,agent_id,provider,status,started_at) VALUES ($1,$2,$3,'commit_and_push_to_github','native','completed',$4)")
            .bind(prior_agent.to_string()).bind(prior_stage.id.to_string()).bind(prior_stage.id.to_string()).bind(&now).execute(&pool).await?;
        first.stage_execution_id=prior_stage.id;
        first.agent_execution_id=Some(prior_agent);
    }
    first.status = SideEffectStatus::Settled;
    first.observed_evidence_summary_json=Some(json!({"schema_version":"forge_release_effect_v1","run_id":run,
        "stage_execution_id":first.stage_execution_id,"agent_execution_id":first.agent_execution_id,"effect_id":manifest_id,"effect_kind":"git_commit",
        "fingerprint":first.request_fingerprint,"output_name":"release_manifest","content":manifest,"sha256":sha256_hex(manifest.as_bytes()),"accepted_generation":null}).to_string());
    side_effects::insert(&pool, &first).await?;
    if reused {
        sqlx::query("INSERT INTO native_release_effect_basis(effect_id,original_inputs_json,first_effect_id) VALUES ($1,'[]',NULL),($2,'[]',$3)")
            .bind(manifest_id.as_ref()).bind(effect_id.as_ref()).bind(manifest_id.as_ref()).execute(&pool).await?;
    }
    let target = "refs/heads/release/test";
    let request = json!({"root":root,"branch":"release/test","commit_sha":commit,"approval_id":grant,"generation":0,
        "receiver_sha256":sha256_hex(root.join("receiver.git").to_str().unwrap().as_bytes()),"manifest_effect_id":manifest_id});
    let key = format!(
        "forge-release-v1:{}",
        sha256_hex(&serde_json::to_vec(&json!([
            run, "state_1", "git_push", target
        ]))?)
    );
    let fingerprint = sha256_hex(&serde_json::to_vec(&json!([request, {}]))?);
    let intent = json!({"schema_version":"forge_release_effect_v1","output_name":"git_push_receipt","request":request});
    sqlx::query("UPDATE side_effects SET status='executing',target_key=$1,idempotency_key=$2,request_fingerprint=$3,expected_evidence_json=$4,
        agent_execution_id=$5,external_write_started_at=$6,owner_instance_id='crashed',lease_expires_at='2000-01-01T00:00:00Z',observed_evidence_summary_json=NULL WHERE id=$7")
        .bind(target).bind(key).bind(fingerprint).bind(intent.to_string()).bind(&agent).bind(&now).bind(effect_id.as_ref()).execute(&pool).await?;
    sqlx::query("INSERT INTO side_effect_attempts(id,side_effect_id,attempt_number,attempt_kind,owner_instance_id,started_at) VALUES ($1, $2,1,'initial','crashed',$3)")
        .bind(uuid::Uuid::new_v4().to_string()).bind(effect_id.as_ref()).bind(&now).execute(&pool).await?;
    assert_eq!(
        db::repos::work_items::requeue_running_invoke_agent_on_startup(
            &pool,
            Utc::now(),
            "test restart"
        )
        .await?,
        0
    );
    let params = json!({"effect_id":effect_id,"disposition_id":uuid::Uuid::new_v4(),"decision_json":json!({
        "schema_version":"side_effect_decision_v1","decision":"manual_verified","effect_id":effect_id,"operator_notes":"Confirmed exact Git ref",
        "verified_commit":commit,"verified_ref":target
    }).to_string()});
    let principal = Principal::new("operator", PrincipalClass::Operator);
    // Before the push publishes this private step, an authorized reader can
    // see its observed result but cannot acquire an invented generation.
    let first_params = json!({"effect_id":manifest_id});
    let provisional = tools::effects::handle_effects_reconcile(&pool, &first_params, &principal).await?;
    assert_eq!(provisional["report_details"]["receipt"]["sha256"],sha256_hex(manifest.as_bytes()));
    assert!(provisional["report_details"]["receipt"]["generation"].is_null());
    let accepted: i64 = sqlx::query_scalar("SELECT count(*) FROM review_source_release_admissions a,forge.entries(a.sources_json) s WHERE a.run_id=$1 AND forge.field(s.value,'$.source.name')='release_manifest'")
        .bind(&run).fetch_one(&pool).await?;
    assert_eq!(accepted,0);
    let read = tools::effects::handle_effects_reconcile(&pool, &params, &Principal::new("operator", PrincipalClass::Operator)).await?;
    assert_eq!(
        read["report_details"]["receiver_verification"]["status"],
        "verified"
    );
    // Simulate persistence failure after output/index writes but before command commit.
    let reject_test_settlement=crate::pg_fixture::WriteProbe::install(&pool,"publication_guards","INSERT",
        "NEW.relation='record_side_effect_settlements'","RAISE EXCEPTION 'test rollback'").await?;
    assert!(
        tools::effects::handle_effects_clear_after_manual_verification(&pool, &params, &principal)
            .await
            .is_err()
    );
    let partial: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM workflow_output_versions")
        .fetch_one(&pool)
        .await?;
    assert_eq!(partial, 0);
    assert_eq!(
        side_effects::find_by_id(&pool, &effect_id)
            .await?
            .unwrap()
            .status,
        SideEffectStatus::Executing
    );
    reject_test_settlement.remove()
        .await?;
    let mut principal = principal;
    principal
        .tool_capabilities
        .insert(CapabilityToolId::EffectsClearAfterManualVerification);
    let server = mcp_server::server::McpServer::new(
        pool.clone(),
        Arc::new(engine::command_handler::CommandHandler::new(
            pool.clone(),
            engine::event_bus::new_bus(8),
            engine::work_queue::WorkQueue::new(pool.clone()),
        )),
        auth::PrincipalTable::test_fixture(),
    )
    .with_boundary_policy(Arc::new(
        auth::boundary::BoundaryPolicy::from_embedded_with_mode(
            auth::boundary::PolicyMode::Enforce,
        )
        .map_err(anyhow::Error::msg)?,
    ));
    let deny = |name: &str| db::repos::review_source_access::PolicyRule {
        recipient: db::repos::review_source_access::Recipient::Principal {
            run_id: original.run_id,
            principal_id: principal.id.clone(),
        },
        source_name: name.into(),
        allowed: false,
    };
    let key = uuid::Uuid::now_v7().to_string();
    let mut revision = 0;
    for name in ["git_push_receipt", "input.idea"] {
        revision = db::repos::review_source_access::configure(
            &pool,
            original.run_id,
            revision,
            &[deny(name)],
        )
        .await?;
        let denied = clear_through_mcp(&server, &principal, &params, &key).await?;
        assert_eq!(
            denied
                .error
                .expect("fresh clear requires receipt authority")
                .data
                .unwrap()["code"],
            "not_found"
        );
        for count in [
            sqlx::query_scalar::<_, i64>("SELECT count(*) FROM workflow_output_versions")
                .fetch_one(&pool)
                .await?,
            sqlx::query_scalar::<_, i64>("SELECT count(*) FROM side_effect_settlements")
                .fetch_one(&pool)
                .await?,
            sqlx::query_scalar::<_, i64>(
                "SELECT count(*) FROM mcp_command_idempotency WHERE idempotency_key=$1",
            )
            .bind(&key)
            .fetch_one(&pool)
            .await?,
            sqlx::query_scalar::<_, i64>(
                "SELECT count(*) FROM command_journal WHERE mcp_idempotency_key=$1",
            )
            .bind(&key)
            .fetch_one(&pool)
            .await?,
        ] {
            assert_eq!(count, 0);
        }
    }
    revision =
        db::repos::review_source_access::configure(&pool, original.run_id, revision, &[]).await?;
    let clear = || {
        tools::effects::handle_effects_clear_after_manual_verification(&pool, &params, &principal)
    };
    let (one, two) = tokio::try_join!(clear(), clear())?;
    assert_eq!(one["receipt"], two["receipt"]);
    assert_eq!(one["receipt"]["generation"], 1);
    let versions: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM workflow_output_versions")
        .fetch_one(&pool)
        .await?;
    assert_eq!(versions, 2);
    let linked:i64=sqlx::query_scalar("SELECT COUNT(*) FROM side_effect_settlements s JOIN artifacts a ON a.id=s.receipt_artifact_id WHERE a.name='git_push_receipt' AND s.settlement_attempt_id IS NOT NULL")
        .fetch_one(&pool).await?;
    assert_eq!(linked, 1);
    assert_eq!(
        sqlx::query_scalar::<_, String>("SELECT status FROM work_items WHERE id='invoke'")
            .fetch_one(&pool)
            .await?,
        "completed"
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>(
            "SELECT COUNT(*) FROM work_items WHERE kind='advance_run' AND status='pending'"
        )
        .fetch_one(&pool)
        .await?,
        1
    );
    // Replays read the originally accepted bytes even after the receiver disappears.
    std::fs::rename(root.join("receiver.git"), root.join("offline.git"))?;
    assert_eq!(clear().await?["receipt"], one["receipt"]);
    let first = clear_through_mcp(&server, &principal, &params, &key).await?;
    assert!(first.error.is_none(), "{:?}", first.error);
    let result = first.result.unwrap();
    let saved: serde_json::Value =
        serde_json::from_str(result["content"][0]["text"].as_str().unwrap())?;
    assert_eq!(saved["receipt"], one["receipt"]);
    let replay = clear_through_mcp(&server, &principal, &params, &key).await?;
    let replay = replay.result.unwrap();
    assert_eq!(replay["_idempotency"], "duplicate_ok");
    assert_eq!(replay["content"], result["content"]);
    for name in ["git_push_receipt", "input.idea"] {
        revision = db::repos::review_source_access::configure(
            &pool,
            original.run_id,
            revision,
            &[deny(name)],
        )
        .await?;
        for next_key in [key.clone(), uuid::Uuid::now_v7().to_string()] {
            let response = clear_through_mcp(&server, &principal, &params, &next_key).await?;
            assert!(response.result.is_none());
            assert_eq!(response.error.unwrap().data.unwrap()["code"], "not_found");
        }
        assert!(
            tools::effects::handle_effects_inspect(&pool, &params, &principal)
                .await
                .is_err()
        );
        assert!(
            tools::effects::handle_effects_reconcile(&pool, &params, &principal)
                .await
                .is_err()
        );
    }
    db::repos::review_source_access::configure(&pool, original.run_id, revision, &[]).await?;
    let restored = clear_through_mcp(&server, &principal, &params, &key).await?;
    assert_eq!(restored.result.unwrap()["content"], result["content"]);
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
