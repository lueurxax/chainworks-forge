//! Native storage controls. Identity and placement proofs belong to the server.
use crate::protocol::{JsonRpcResponse, McpTool};
use anyhow::Result;
use db::{repos::review_source_access::Recipient, review_storage as storage};
use domain::ids::RunId;
use serde::Deserialize;
use serde_json::{json, Value};
use sqlx::SqlitePool;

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
        spec("review_history.search.v1","Search only accepted source-authorized review history. Cursors pin the applied corpus and policy for ten minutes.",
            json!({"run_id":{"type":"string","format":"uuid"},"query":{"type":"string","maxLength":4096},"language":{"type":"string","enum":["ru","en","auto"]},"review_pass_id":{"type":"string"},"limit":{"type":"integer","minimum":1,"maximum":100},"cursor":{"type":"string"}}),
            &["run_id","query","language","limit"]),
        spec("review_storage.get.v1","Read source-authorized storage route, recovery state and native admission diagnostics.",
            json!({"run_id":{"type":"string","format":"uuid"}}), &["run_id"]),
        spec("review_storage.route.v1","Global operator: select initial placement before any output is accepted. PostgreSQL requires native admission proof or an explicitly isolated test backend.",
            json!({"run_id":{"type":"string","format":"uuid"},"expected_epoch":{"type":"integer","minimum":1},"backend":{"type":"string","enum":["sqlite_indexed_v1","postgresql_v1"]}}),
            &["run_id","expected_epoch","backend"]),
        spec("review_storage.transfer.v1","Global operator: freeze and verify a run's complete accepted history before changing its storage route.",
            json!({"run_id":{"type":"string","format":"uuid"},"backend":{"type":"string","enum":["sqlite_indexed_v1","postgresql_v1"]},"idempotency_key":{"type":"string","minLength":1,"maxLength":1024}}),
            &["run_id","backend","idempotency_key"]),
        spec("review_storage.backup.v1","Global operator: resume or create a coordinated verified backup at a daemon-owned destination.",json!({}),&[]),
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
struct RunArgs {
    run_id: RunId,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RouteArgs {
    run_id: RunId,
    expected_epoch: i64,
    backend: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TransferArgs {
    run_id: RunId,
    backend: String,
    idempotency_key: String,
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

async fn allow_postgres(pool: &SqlitePool, backend: &str) -> Result<()> {
    if backend != storage::POSTGRES_BACKEND {
        return Ok(());
    }
    if storage::is_fixture_backend(pool).await? {
        return Ok(());
    }
    let admission = engine::review_storage_activation::readback(pool).await?;
    anyhow::ensure!(
        admission["new_postgresql_admission_enabled"] == true
            && storage::backend_is_production_verified(pool).await?,
        "review_storage_native_proof_required"
    );
    Ok(())
}

pub async fn execute(
    name: &str,
    pool: &SqlitePool,
    params: Value,
    principal: &auth::Principal,
) -> Result<Value> {
    match name {
        "review_history.search.v1" => {
            let args: SearchArgs = serde_json::from_value(params)?;
            auth::review_context::require_run(principal, args.run_id)
                .map_err(anyhow::Error::msg)?;
            let recipient = Recipient::Principal {
                run_id: args.run_id,
                principal_id: principal.id.clone(),
            };
            Ok(serde_json::to_value(
                storage::search::search(
                    pool,
                    &recipient,
                    &storage::search::SearchRequest {
                        query: args.query,
                        language: args.language,
                        review_pass_id: args.review_pass_id,
                        limit: args.limit,
                        cursor: args.cursor,
                    },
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
                "review_storage.route.v1" => {
                    let args: RouteArgs = serde_json::from_value(params)?;
                    allow_postgres(pool, &args.backend).await?;
                    Ok(serde_json::to_value(
                        storage::set_route(pool, args.run_id, args.expected_epoch, &args.backend)
                            .await?,
                    )?)
                }
                "review_storage.transfer.v1" => {
                    let args: TransferArgs = serde_json::from_value(params)?;
                    allow_postgres(pool, &args.backend).await?;
                    Ok(serde_json::to_value(
                        storage::recovery::transfer(
                            pool,
                            args.run_id,
                            &args.backend,
                            &args.idempotency_key,
                        )
                        .await?,
                    )?)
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
                        let filename: String = sqlx::query_scalar(
                            "SELECT file FROM pragma_database_list WHERE name='main'",
                        )
                        .fetch_one(pool)
                        .await?;
                        anyhow::ensure!(!filename.is_empty(), "backup_requires_file_database");
                        let destination =
                            std::path::PathBuf::from(format!("{filename}.review-storage-backups"))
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
    let text = error
        .downcast_ref::<storage::StorageError>()
        .map(|error| error.code().to_owned())
        .unwrap_or_else(|| error.to_string());
    let code = match text.as_str() {
        "storage_unavailable"
        | "accepted_data_missing"
        | "integrity_mismatch"
        | "not_found"
        | "search_snapshot_expired"
        | "review_storage_route_changed"
        | "review_storage_candidate_expired"
        | "review_storage_native_proof_required"
        | "review_storage_admission_conflict"
        | "review_storage_gate_failed"
        | "review_storage_source_changed"
        | "operating_budget_missing"
        | "operating_budget_exceeded"
        | "placement_metric_regression"
        | "search_quality_proof_required" => text.as_str(),
        _ => "invalid_request",
    };
    JsonRpcResponse::error_with_data(
        id,
        if code == "not_found" { -32002 } else { -32009 },
        code,
        json!({"code":code,"retryable":code=="storage_unavailable","request_id":crate::request_context::current_request_id()}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn review_storage_management_rejects_scoped_and_provider_principals() -> Result<()> {
        let pool = db::pool::create_pool("sqlite::memory:").await?;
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
        let pool = db::pool::create_pool("sqlite::memory:").await?;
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
            "review_storage.transfer.v1",
            "review_storage.backup.v1",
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
    async fn review_storage_scoped_readback_omits_service_progress() -> Result<()> {
        let pool = db::pool::create_pool("sqlite::memory:").await?;
        let run = RunId::new();
        let idea = domain::ids::IdeaId::new().to_string();
        sqlx::query(
            "INSERT INTO ideas(id,title,body,created_at) VALUES(?,'storage','trial','now')",
        )
        .bind(&idea)
        .execute(&pool)
        .await?;
        sqlx::query("INSERT INTO runs(id,idea_id,workflow_id,workflow_title,workspace_root,artifact_root,started_at) VALUES(?,?,'storage','storage','unused','unused','now')").bind(run.to_string()).bind(idea).execute(&pool).await?;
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
        let pool = db::pool::create_pool("sqlite::memory:").await?;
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
