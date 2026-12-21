//! Native storage controls. Identity and placement proofs belong to the server.
use crate::protocol::{JsonRpcResponse, McpTool};
use anyhow::Result;
use db::{repos::review_source_access::Recipient, review_storage as storage};
use domain::ids::RunId;
use serde::Deserialize;
use serde_json::{json, Value};
use sqlx::PgPool;

fn spec(name: &str, description: &str, properties: Value, required: &[&str]) -> McpTool {
    McpTool {
        name: name.into(),
        description: description.into(),
        input_schema: json!({"type":"object","additionalProperties":false,"properties":properties,"required":required}),
        output_schema: None,
    }
}

pub fn tool_specs() -> Vec<McpTool> {
    vec![
        spec("review_history.list.v1","List accepted review items through the local source-authorized index, independently of optional text search. generation is the reviewed proposal's producing generation.",
            json!({"run_id":{"type":"string","format":"uuid"},"scope":{"type":"string","maxLength":1024},"review_pass_id":{"type":"string","maxLength":1024},"generation":{"type":"integer","minimum":1},"status":{"type":"string","enum":["verified","open","unverified"]},"limit":{"type":"integer","minimum":1,"maximum":100},"after":{"type":"string","maxLength":4096}}), &["run_id","limit"]),
        spec("review_history.search.v1","Search only accepted source-authorized review history. Cursors pin the applied corpus and policy for ten minutes.",
            json!({"run_id":{"type":"string","format":"uuid"},"query":{"type":"string","maxLength":4096},"language":{"type":"string","enum":["ru","en","auto"]},"review_pass_id":{"type":"string"},"limit":{"type":"integer","minimum":1,"maximum":100},"cursor":{"type":"string"}}),
            &["run_id","query","language","limit"]),
        spec("review_storage.get.v1","Read source-authorized storage route, recovery state and native admission diagnostics.",
            json!({"run_id":{"type":"string","format":"uuid"}}), &["run_id"]),
        spec("review_storage.backup.v1","Global operator: resume or create a coordinated verified backup at a daemon-owned destination.",json!({}),&[]),
        spec("review_storage.backup.cancel.v1","Global operator: cancel the identified pending backup window and release its publication barrier.",
            json!({"backup_id":{"type":"string","format":"uuid"}}),&["backup_id"]),
        spec("review_storage.archive.v1","Global operator: independently archive an accepted event to the daemon-owned recovery store.",
            json!({"event_id":{"type":"integer","minimum":1}}),&["event_id"]),
        spec("review_storage.restore.v1","Global operator: restore the identified last verified backup and accepted archives from daemon-owned paths. The expected backup ID prevents restoring a changed recovery point.",
            json!({"expected_backup_id":{"type":"string","format":"uuid"}}),&["expected_backup_id"]),
        spec("review_storage.admission.get.v1","Global operator: read executed storage proof and new-run admission state.",json!({}),&[]),
        spec("review_storage.admission.attest.v1","Global operator: execute the fixed native review-storage gate with operating budgets. Caller success flags and report paths are not accepted.",
            json!({"expected_revision":{"type":"integer","minimum":0},"target":{"type":"string","enum":["placement","search"]},"budgets":{"type":"object","additionalProperties":false,"required":["rpo_seconds","rto_seconds","backup_pause_seconds","minimum_free_disk_bytes","new_paid_services_allowed"],"properties":{"rpo_seconds":{"type":"integer","minimum":1},"rto_seconds":{"type":"integer","minimum":1},"backup_pause_seconds":{"type":"integer","minimum":1},"minimum_free_disk_bytes":{"type":"integer","minimum":1},"new_paid_services_allowed":{"type":"boolean"},"max_recurring_cost_usd":{"type":"number","minimum":0}}}}),
            &["expected_revision","budgets"]),
        spec("review_storage.admission.disable.v1","Global operator: close new PostgreSQL or history-search enrollment while retaining registered routes and accepted versions.",
            json!({"expected_revision":{"type":"integer","minimum":0},"target":{"type":"string","enum":["placement","search"]}}), &["expected_revision"]),
    ]
}

fn require_operator(principal: &auth::Principal) -> Result<()> {
    anyhow::ensure!(
        principal.class == auth::PrincipalClass::Operator && principal.run_scope.is_none(),
        "not_found"
    );
    anyhow::ensure!(
        principal
            .tool_capabilities
            .contains(&auth::CapabilityToolId::ReviewStorageManage),
        "not_found"
    );
    Ok(())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SearchArgs {
    run_id: RunId,
    query: String,
    language: String,
    review_pass_id: Option<String>,
    limit: u32,
    cursor: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ListArgs {
    run_id: RunId,
    scope: Option<String>,
    review_pass_id: Option<String>,
    generation: Option<i64>,
    status: Option<String>,
    limit: u32,
    after: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RunArgs {
    run_id: RunId,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BackupCancelArgs {
    backup_id: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ArchiveArgs {
    event_id: i64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RestoreArgs {
    expected_backup_id: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RevisionArgs {
    expected_revision: i64,
    #[serde(default)]
    target: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AttestArgs {
    expected_revision: i64,
    #[serde(default)]
    budgets: Value,
    #[serde(default)]
    target: Option<String>,
}


pub async fn execute(
    name: &str,
    pool: &PgPool,
    params: Value,
    principal: &auth::Principal,
) -> Result<Value> {
    match name {
        "review_history.list.v1" => {
            let args: ListArgs = serde_json::from_value(params)?;
            auth::review_context::require_run(principal,args.run_id).map_err(anyhow::Error::msg)?;
            let recipient=Recipient::Principal{run_id:args.run_id,principal_id:principal.id.clone()};
            Ok(serde_json::to_value(storage::accepted_list::list(pool,&recipient,
                &storage::accepted_list::ListRequest{
                    scope:args.scope,review_pass_id:args.review_pass_id,generation:args.generation,
                    status:args.status,limit:args.limit,after:args.after,
                }).await?)?)
        }
        "review_history.search.v1" => {
            let args: SearchArgs = serde_json::from_value(params)?;
            auth::review_context::require_run(principal, args.run_id)
                .map_err(anyhow::Error::msg)?;
            let recipient = Recipient::Principal {
                run_id: args.run_id,
                principal_id: principal.id.clone(),
            };
            let revision = engine::review_storage_activation::require_search_admission(pool).await?;
            Ok(serde_json::to_value(
                storage::search::search_with_admission(
                    pool,
                    &recipient,
                    &storage::search::SearchRequest {
                        query: args.query,
                        language: args.language,
                        review_pass_id: args.review_pass_id,
                        limit: args.limit,
                        cursor: args.cursor,
                    },
                    revision,
                )
                .await?,
            )?)
        }
        "review_storage.get.v1" => {
            let args: RunArgs = serde_json::from_value(params)?;
            auth::review_context::require_run(principal, args.run_id)
                .map_err(anyhow::Error::msg)?;
            graphql_server::review_context::storage_readback(pool, args.run_id, principal).await
        }
        _ => {
            require_operator(principal)?;
            match name {
                "review_storage.restore.v1" => {
                    let args: RestoreArgs = serde_json::from_value(params)?;
                    uuid::Uuid::parse_str(&args.expected_backup_id).map_err(|_|anyhow::anyhow!("invalid_request"))?;
                    let missing = storage::lifecycle::restore_last_verified_expected(pool, &args.expected_backup_id).await?;
                    Ok(json!({"backup_id":args.expected_backup_id,"restored":missing.is_empty(),
                        "status":if missing.is_empty(){"ready"}else{"hold"},"missing_generations":missing}))
                }
                "review_storage.backup.cancel.v1" => {
                    let args: BackupCancelArgs = serde_json::from_value(params)?;
                    uuid::Uuid::parse_str(&args.backup_id).map_err(|_|anyhow::anyhow!("invalid_request"))?;
                    storage::lifecycle::cancel_pending_backup(pool, &args.backup_id).await?;
                    Ok(json!({"backup_id":args.backup_id,"cancelled":true}))
                }
                "review_storage.archive.v1" => {
                    let args: ArchiveArgs = serde_json::from_value(params)?;
                    let hash = storage::lifecycle::archive_accepted_event(pool, args.event_id).await?;
                    Ok(json!({"event_id":args.event_id,"manifest_hash":hash,"archive_verified":true}))
                }
                "review_storage.backup.v1" => {
                    let _: std::collections::BTreeMap<String, Value> =
                        serde_json::from_value(params.clone())?;
                    anyhow::ensure!(
                        params.as_object().is_some_and(|object| object.is_empty()),
                        "invalid_request"
                    );
                    let window = if let Some(window) =
                        storage::recovery::pending_backup(pool).await?
                    {
                        window
                    } else {
                        let destination = storage::lifecycle::owned_root(pool,"backups").await?
                                .join(uuid::Uuid::new_v4().to_string());
                        storage::recovery::begin_backup(pool, &destination).await?
                    };
                    Ok(serde_json::to_value(
                        storage::recovery::complete_backup(pool, &window).await?,
                    )?)
                }
                "review_storage.admission.get.v1" => {
                    engine::review_storage_activation::readback(pool).await
                }
                "review_storage.admission.disable.v1" => {
                    let args: RevisionArgs = serde_json::from_value(params)?;
                    let target =
                        engine::review_storage_activation::parse_target(args.target.as_deref())?;
                    engine::review_storage_activation::disable_target(
                        pool,
                        args.expected_revision,
                        target,
                    )
                    .await
                }
                "review_storage.admission.attest.v1" => {
                    let args: AttestArgs = serde_json::from_value(params)?;
                    let target =
                        engine::review_storage_activation::parse_target(args.target.as_deref())?;
                    engine::review_storage_activation::attest_and_enable_from_json(
                        pool,
                        args.expected_revision,
                        args.budgets,
                        target,
                    )
                    .await
                }
                _ => anyhow::bail!("invalid_request"),
            }
        }
    }
}

pub fn error_response(id: Option<Value>, error: &anyhow::Error) -> JsonRpcResponse {
    let text = if let Some(storage_error) = error.downcast_ref::<storage::StorageError>() {
        storage_error.code().to_owned()
    } else if error.is::<db::writer::QueuedTransactionDeadline>()
        && !error.is::<db::repos::review_source_access::AccessError>()
    {
        storage::StorageError::Unavailable.code().to_owned()
    } else {
        error.to_string()
    };
    let code = match text.as_str() {
        "storage_unavailable"
        | "accepted_data_missing"
        | "integrity_mismatch"
        | "idempotency_conflict"
        | "not_found"
        | "search_snapshot_expired"
        | "review_storage_route_changed"
        | "review_storage_candidate_expired"
        | "review_storage_native_proof_required"
        | "review_storage_admission_conflict"
        | "review_storage_attestation_cleanup_unconfirmed"
        | "review_storage_gate_failed"
        | "review_storage_source_changed"
        | "operating_budget_missing"
        | "operating_budget_exceeded"
        | "placement_metric_regression"
        | "search_quality_proof_required"
        | "verified_backup_missing"
        | "verified_backup_changed"
        | "restore_basis_changed"
        | "review_storage_lifecycle_busy"
        | "search_overloaded"
        | "list_overloaded" => text.as_str(),
        "invalid_list_request" => "invalid_request",
        _ => "invalid_request",
    };
    JsonRpcResponse::error_with_data(
        id,
        if code == "not_found" { -32002 } else { -32009 },
        code,
        json!({"code":code,"retryable":matches!(code,"storage_unavailable"|"search_overloaded"|"list_overloaded"|"review_storage_lifecycle_busy"),"request_id":crate::request_context::current_request_id()}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn review_storage_writer_deadlines_are_retryable_only_for_typed_storage_failures() {
        use db::repos::review_source_access::AccessError;
        use db::writer::QueuedTransactionDeadline;

        let context = "review_storage.search_snapshot";
        for deadline in [
            QueuedTransactionDeadline::Admission { context },
            QueuedTransactionDeadline::BeforeBegin { context },
        ] {
            let imitation = anyhow::Error::msg(deadline.to_string());
            let failure = error_response(None, &imitation).error.unwrap();
            assert_eq!(failure.message, "invalid_request");
            assert_eq!(failure.data.unwrap()["retryable"], false);

            let error = anyhow::Error::new(deadline).context("private writer details");
            let response = error_response(Some(json!(42)), &error);
            assert_eq!(response.id, Some(json!(42)));
            let failure = response.error.unwrap();
            assert_eq!(failure.code, -32009);
            assert_eq!(failure.message, "storage_unavailable");
            assert_eq!(
                failure.data.unwrap(),
                json!({"code":"storage_unavailable","retryable":true,"request_id":null})
            );

            let denied = error.context(AccessError::NotFound);
            let failure = error_response(None, &denied).error.unwrap();
            assert_eq!(failure.code, -32002);
            assert_eq!(failure.message, "not_found");
            assert_eq!(failure.data.unwrap()["retryable"], false);
        }
    }

    #[test]
    fn attestation_cleanup_hold_is_explicit_and_non_retryable() {
        let error = engine::review_storage_activation::ActivationError::CleanupUnconfirmed.into();
        let failure = error_response(None, &error).error.unwrap();
        assert_eq!(failure.message, "review_storage_attestation_cleanup_unconfirmed");
        assert_eq!(failure.data.unwrap()["retryable"], false);
    }

    #[tokio::test]
    async fn review_storage_management_rejects_scoped_and_provider_principals() -> Result<()> {
        let pool = crate::pg_fixture::open("").await?;
        for class in [
            auth::PrincipalClass::Agent,
            auth::PrincipalClass::Observer,
            auth::PrincipalClass::ReadOnlyOperator,
        ] {
            let principal = auth::Principal::new("recipient", class);
            let error = execute(
                "review_storage.admission.disable.v1",
                &pool,
                json!({"expected_revision":0}),
                &principal,
            )
            .await
            .unwrap_err();
            assert_eq!(error.to_string(), "not_found");
        }
        let mut operator = auth::Principal::new("operator", auth::PrincipalClass::Operator);
        operator.run_scope = Some(vec![RunId::new().to_string()]);
        assert!(execute(
            "review_storage.admission.get.v1",
            &pool,
            json!({}),
            &operator
        )
        .await
        .is_err());
        Ok(())
    }

    #[tokio::test]
    async fn review_storage_caller_cannot_supply_success_or_receipt_path() -> Result<()> {
        let pool = crate::pg_fixture::open("").await?;
        let operator = auth::Principal::new("operator", auth::PrincipalClass::Operator);
        let error = execute(
            "review_storage.admission.attest.v1",
            &pool,
            json!({
            "expected_revision":0,"production_eligible":true,"report_path":"/tmp/caller.json",
            "budgets":{"rpo_seconds":60,"rto_seconds":120,"backup_pause_seconds":60,
                "minimum_free_disk_bytes":10737418240_u64,"new_paid_services_allowed":false}}),
            &operator,
        )
        .await
        .unwrap_err();
        assert!(error.to_string().contains("unknown field"));
        assert_eq!(
            engine::review_storage_activation::readback(&pool).await?
                ["new_postgresql_admission_enabled"],
            false
        );
        Ok(())
    }

    #[test]
    fn review_storage_tool_listing_includes_native_capability_registry() {
        for name in [
            "review_history.search.v1",
            "review_storage.get.v1",
            "review_storage.route.v1",
            "review_storage.backup.v1",
            "review_storage.backup.cancel.v1",
            "review_storage.archive.v1",
            "review_storage.restore.v1",
            "review_storage.admission.attest.v1",
        ] {
            let capability = crate::tools::capability_id_for(name).unwrap();
            assert!(
                crate::tools::all_capability_tool_ids().contains(&capability),
                "{name} hidden from native listing"
            );
        }
    }
    #[tokio::test]
    async fn review_storage_public_list_is_independent_of_search_admission() -> Result<()> {
        let pool = crate::pg_fixture::open("").await?;
        let run = RunId::new();
        let idea = domain::ids::IdeaId::new().to_string();
        sqlx::query("INSERT INTO ideas(id,title,body,created_at) VALUES($1,'mandatory list','test','now')")
            .bind(&idea).execute(&pool).await?;
        sqlx::query("INSERT INTO runs(id,idea_id,workflow_id,workflow_title,workspace_root,artifact_root,started_at) VALUES($1,$2,'storage','storage','unused','unused','now')")
            .bind(run.to_string()).bind(idea).execute(&pool).await?;
        let operator = auth::Principal::new("operator", auth::PrincipalClass::Operator);
        let result = execute("review_history.list.v1", &pool,
            json!({"run_id":run,"limit":10}), &operator).await;
        assert!(result.is_ok(), "mandatory list must work while optional search is disabled: {result:?}");
        assert_eq!(result.unwrap()["items"], json!([]));
        Ok(())
    }

    #[tokio::test]
    async fn review_storage_public_lifecycle_cancel_releases_pending_window() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let pool = crate::pg_fixture::open(&format!("{}", directory.path().join("control-plane.db").display())).await?;
        db::writer::register_shared_writer(&pool, std::sync::Arc::new(db::writer::DbWriter::new(pool.clone()))).await?;
        let window = storage::recovery::begin_backup(&pool, &directory.path().join("backup")).await?;
        let operator = auth::Principal::new("operator", auth::PrincipalClass::Operator);
        let result = execute("review_storage.backup.cancel.v1", &pool,
            json!({"backup_id":window.backup_id}), &operator).await;
        assert!(result.is_ok(), "operator cancellation path is not available: {result:?}");
        assert!(storage::recovery::pending_backup(&pool).await?.is_none());
        let denied = auth::Principal::new("observer", auth::PrincipalClass::Observer);
        let error = execute("review_storage.backup.cancel.v1", &pool,
            json!({"backup_id":window.backup_id}), &denied).await.unwrap_err();
        assert_eq!(error_response(None, &error).error.unwrap().message, "not_found");
        Ok(())
    }

    #[tokio::test]
    async fn review_storage_public_restore_requires_operator_and_exact_backup() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let pool = crate::pg_fixture::open(&format!("{}", directory.path().join("control-plane.db").display())).await?;
        db::writer::register_shared_writer(&pool, std::sync::Arc::new(db::writer::DbWriter::new(pool.clone()))).await?;
        let operator = auth::Principal::new("operator", auth::PrincipalClass::Operator);
        let expected = uuid::Uuid::new_v4().to_string();
        let error = execute("review_storage.restore.v1", &pool,
            json!({"expected_backup_id":expected}), &operator).await.unwrap_err();
        assert_eq!(error.to_string(), "verified_backup_missing", "restore must reach the daemon-owned verified-backup path");
        let error = execute("review_storage.restore.v1", &pool,
            json!({"expected_backup_id":expected,"path":"/tmp/caller-backup"}), &operator).await.unwrap_err();
        assert!(error.to_string().contains("unknown field"));
        let observer = auth::Principal::new("observer", auth::PrincipalClass::Observer);
        let error = execute("review_storage.restore.v1", &pool,
            json!({"expected_backup_id":expected}), &observer).await.unwrap_err();
        assert_eq!(error.to_string(), "not_found");
        Ok(())
    }

    #[tokio::test]
    async fn placement_transfer_is_absent_from_the_tool_registry() -> Result<()> {
        for name in ["review_storage.transfer.v1","review_storage_transfer_v1"] {
            assert!(crate::tools::capability_id_for(name).is_none());
        }
        Ok(())
    }

    #[tokio::test]
    async fn transfer_cannot_switch_an_existing_run_even_for_the_operator() -> Result<()> {
        let pool = crate::pg_fixture::registered("").await?;
        let run = RunId::new();
        let idea = domain::ids::IdeaId::new().to_string();
        sqlx::query("INSERT INTO ideas(id,title,body,created_at) VALUES($1,'pg','test','now')")
            .bind(&idea).execute(&pool).await?;
        sqlx::query("INSERT INTO runs(id,idea_id,workflow_id,workflow_title,workspace_root,artifact_root,started_at)
            VALUES($1,$2,'storage','storage','unused','unused','now')")
            .bind(run.to_string()).bind(idea).execute(&pool).await?;
        let operator=auth::Principal::new("operator",auth::PrincipalClass::Operator);
        for backend in ["retired", storage::POSTGRES_BACKEND] {
            let args=json!({"run_id":run,"backend":backend,"idempotency_key":"old-transfer"});
            assert!(execute("review_storage.transfer.v1",&pool,args,&operator).await.is_err());
            crate::pg_fixture::require_route(&pool,run,1,storage::POSTGRES_BACKEND).await?;
        }
        Ok(())
    }

    #[tokio::test]
    async fn review_storage_public_search_honors_disabled_or_stale_admission() -> Result<()> {
        let pool = crate::pg_fixture::open("").await?;
        // A quality fixture alone is permitted to search without enrollment.
        // Exercise the same admission path as a service on this isolated owner.
        let pg = storage::backend_for(&pool).await?.unwrap();
        storage::install_verified_backend(&pool, pg).await?;
        assert!(!storage::is_fixture_backend(&pool).await?);
        let run = RunId::new();
        let idea = domain::ids::IdeaId::new().to_string();
        sqlx::query("INSERT INTO ideas(id,title,body,created_at) VALUES($1,'search admission','test','now')")
            .bind(&idea).execute(&pool).await?;
        sqlx::query("INSERT INTO runs(id,idea_id,workflow_id,workflow_title,workspace_root,artifact_root,started_at) VALUES($1,$2,'storage','storage','unused','unused','now')")
            .bind(run.to_string()).bind(idea).execute(&pool).await?;
        let operator = auth::Principal::new("operator", auth::PrincipalClass::Operator);
        for stale in [false, true] {
            sqlx::query("UPDATE review_storage_admission SET search_enabled=$1,search_proof_json='{}'")
                .bind(i64::from(stale)).execute(&pool).await?;
            let result = execute("review_history.search.v1", &pool,
                json!({"run_id":run,"query":"history","language":"en","limit":1}), &operator).await;
            assert!(result.is_err(), "public search bypassed disabled or stale admission: {result:?}");
            let response = error_response(Some(json!(1)), &result.unwrap_err());
            assert_eq!(response.error.unwrap().message, "search_quality_proof_required");
        }
        Ok(())
    }

    #[tokio::test]
    async fn review_storage_scoped_readback_omits_service_progress() -> Result<()> {
        let pool = crate::pg_fixture::open("").await?;
        let run = RunId::new();
        let idea = domain::ids::IdeaId::new().to_string();
        sqlx::query(
            "INSERT INTO ideas(id,title,body,created_at) VALUES($1,'storage','trial','now')",
        )
        .bind(&idea)
        .execute(&pool)
        .await?;
        sqlx::query("INSERT INTO runs(id,idea_id,workflow_id,workflow_title,workspace_root,artifact_root,started_at) VALUES($1,$2,'storage','storage','unused','unused','now')").bind(run.to_string()).bind(idea).execute(&pool).await?;
        let mut operator = auth::Principal::new("scoped", auth::PrincipalClass::Operator);
        operator.run_scope = Some(vec![run.to_string()]);
        let result = execute(
            "review_storage.get.v1",
            &pool,
            json!({"run_id":run}),
            &operator,
        )
        .await?;
        assert_eq!(result["route"]["run_id"], run.to_string());
        for key in [
            "projection_checkpoint",
            "last_verified_backup",
            "archive_verified_frontier",
            "pending_backup",
            "admission",
        ] {
            assert!(result.get(key).is_none(), "scoped read leaked {key}");
        }
        operator.run_scope = None;
        let global = execute(
            "review_storage.get.v1",
            &pool,
            json!({"run_id":run}),
            &operator,
        )
        .await?;
        assert!(global.get("projection_checkpoint").is_some());
        assert!(global.get("admission").is_some());
        assert_eq!(global["admission"]["history_search_admission_enabled"], false);
        assert_eq!(global["admission"]["native_behavioral_gate_status"], "not_run");
        assert_eq!(global["admission"]["placement_trial_status"], "not_run");
        Ok(())
    }

    #[tokio::test]
    async fn review_storage_admission_attest_enforces_budgets_and_separate_targets() -> Result<()> {
        let pool = crate::pg_fixture::open("").await?;
        let operator = auth::Principal::new("operator", auth::PrincipalClass::Operator);

        let missing_err = execute(
            "review_storage.admission.attest.v1",
            &pool,
            json!({
                "expected_revision": 0,
                "budgets": {
                    "rpo_seconds": 60,
                    "rto_seconds": 120,
                    "backup_pause_seconds": 60,
                    "minimum_free_disk_bytes": 10737418240_u64
                }
            }),
            &operator,
        )
        .await
        .unwrap_err();
        let missing_resp = error_response(Some(json!(1)), &missing_err);
        assert_eq!(
            missing_resp.error.as_ref().unwrap().message,
            "operating_budget_missing"
        );

        let exceeded_err = execute(
            "review_storage.admission.attest.v1",
            &pool,
            json!({
                "expected_revision": 0,
                "target": "search",
                "budgets": {
                    "rpo_seconds": 60,
                    "rto_seconds": 120,
                    "backup_pause_seconds": 60,
                    "minimum_free_disk_bytes": 10737418240_u64,
                    "new_paid_services_allowed": true
                }
            }),
            &operator,
        )
        .await
        .unwrap_err();
        let exceeded_resp = error_response(Some(json!(2)), &exceeded_err);
        assert_eq!(
            exceeded_resp.error.as_ref().unwrap().message,
            "operating_budget_exceeded"
        );

        let disabled_search = execute(
            "review_storage.admission.disable.v1",
            &pool,
            json!({"expected_revision": 0, "target": "search"}),
            &operator,
        )
        .await?;
        assert_eq!(disabled_search["revision"], 1);
        assert_eq!(disabled_search["history_search_admission_enabled"], false);
        assert_eq!(disabled_search["search_reason"], "operator_disabled");
        Ok(())
    }
}
