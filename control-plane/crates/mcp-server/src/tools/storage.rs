use std::path::PathBuf;

use anyhow::Result;
use db::writer::DbWriterHeartbeat;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use sqlx::PgPool;

use super::tool_spec;
use crate::protocol::McpTool;

pub const ERR_UNAVAILABLE: &str = "unavailable";
pub const ERR_STALE: &str = "stale";
pub const ERR_UNAUTHORIZED: &str = "unauthorized";
pub const ERR_INVALID_INPUT: &str = "invalid_input";
pub const ERR_MAINTENANCE_DISABLED: &str = "maintenance_disabled";
pub const ERR_TIMEOUT: &str = "timeout";
pub const ERR_HOT_READ_FORBIDDEN_DEPENDENCY: &str = "hot_read_forbidden_dependency";
pub const ERR_HOT_READ_CIRCUIT_OPEN: &str = "hot_read_circuit_open";
const PROJECTION_NAME_MAX_BYTES: usize = 128;
const SOURCE_NAME_MAX_BYTES: usize = 128;
pub const ERR_PROJECTION_UNAVAILABLE: &str = "projection_unavailable";
pub const ERR_NOT_FOUND: &str = "not_found";
pub const ERR_RETENTION_PRUNED: &str = "retention_pruned";
pub const ERR_BUSY: &str = "busy";
pub const ERR_THROTTLED: &str = "throttled";
pub const ERR_PROJECTION_REBUILD_POISONED: &str = "projection_rebuild_poisoned";
pub const ERR_CONFLICT: &str = "conflict";

pub fn typed_error(
    tool: &str,
    code: &str,
    message: impl Into<String>,
    request_id: Option<&str>,
) -> Value {
    typed_error_full(tool, code, message, None, None, request_id)
}

pub fn typed_error_full(
    tool: &str,
    code: &str,
    message: impl Into<String>,
    retry_after_ms: Option<i64>,
    hot_read: Option<Value>,
    request_id: Option<&str>,
) -> Value {
    let mut err = json!({
        "error": true,
        "errorCode": code,
        "message": message.into(),
        "tool": tool,
    });
    if let Some(rid) = request_id
        .map(str::to_string)
        .or_else(crate::request_context::current_request_id)
    {
        err["requestId"] = json!(rid);
    }
    if let Some(retry) = retry_after_ms {
        err["retryAfterMs"] = json!(retry);
    }
    if let Some(hr) = hot_read {
        err["hotRead"] = hr;
    }
    err
}

fn repair_slot_public_error(error: &anyhow::Error) -> (&'static str, &'static str) {
    let msg = error.to_string();
    if msg.contains("operation not found") {
        (ERR_NOT_FOUND, "operation not found")
    } else if msg.contains("operation is not repairable") {
        (ERR_CONFLICT, "operation is not repairable")
    } else if msg.contains("slot generation mismatch") {
        (ERR_CONFLICT, "slot generation mismatch")
    } else {
        (ERR_UNAVAILABLE, "repair slot failed")
    }
}

fn public_reference(prefix: &str, raw: &str) -> String {
    let digest = Sha256::digest(raw.as_bytes());
    let short: String = format!("{digest:x}").chars().take(16).collect();
    format!("{prefix}:{short}")
}

fn public_maintenance_operation(op: &db::repos::maintenance::MaintenanceOperation) -> Value {
    json!({
        "operationId": public_reference("maintenance_operation", &op.id),
        "operationKind": op.operation_kind,
        "status": op.status,
        "slotGeneration": op.slot_generation,
        "startedAtMs": op.started_at_ms,
        "completedAtMs": op.completed_at_ms,
        "error": op.error.as_ref().map(|_| "maintenance_operation_failed"),
        "detailsRedacted": true,
    })
}

pub fn tool_specs() -> Vec<McpTool> {
    let projection_clear_schema = || {
        json!({
            "type": "object",
            "properties": {
                "projectionName": { "type": "string", "description": "Name of the projection" },
                "sourceName": { "type": "string", "description": "Name of the source" },
                "idempotency_key": {
                    "type": "string",
                    "description": "UUIDv7 idempotency key for MCP transport-level retry safety"
                }
            },
            "required": ["projectionName", "sourceName", "idempotency_key"]
        })
    };
    vec![
        tool_spec(
            "storage.health",
            "Read P075 storage health with units, freshness, thresholds, and kill-switch state",
            json!({
                "type": "object",
                "properties": { "includeThresholds": { "type": "boolean", "default": true } }
            }),
        ),
        tool_spec(
            "storage.write_pressure",
            "Read the latest P075 storage write-pressure snapshot",
            json!({
                "type": "object",
                "properties": {
                    "windowSeconds": { "type": "integer", "minimum": 30, "maximum": 3600, "default": 300 },
                    "includeLanes": { "type": "boolean", "default": true }
                }
            }),
        ),
        tool_spec(
            "storage.evidence_spool_summary",
            "Read compact P075 evidence spool metadata counts and byte totals",
            json!({
                "type": "object",
                "properties": {
                    "runId": { "type": "string" },
                    "includeOrphans": { "type": "boolean", "default": true }
                }
            }),
        ),
        tool_spec(
            "storage.reconcile_evidence_orphans",
            "Run the P075 evidence orphan sweep and backfill recovered_orphan metadata. runId is required for non-dry-run calls.",
            json!({
                "type": "object",
                "properties": {
                    "runId": {
                        "type": "string",
                        "description": "Run ID to scope the sweep. Required when dryRun=false."
                    },
                    "dryRun": { "type": "boolean", "default": true },
                    "maxFiles": { "type": "integer", "minimum": 1, "maximum": 1000, "default": 1000 }
                }
            }),
        ),
        tool_spec(
            "storage.maintenance.repair_slot",
            "Repair an orphaned or stuck maintenance operation slot via CAS (Proposal 087)",
            json!({
                "type": "object",
                "properties": {
                    "operationId": { "type": "string", "description": "ID of the operation to repair" },
                    "slotGeneration": {
                        "type": "integer",
                        "description": "The expected slot_generation for the CAS update"
                    },
                    "idempotencyKey": {
                        "type": "string",
                        "description": "Idempotency key for the repair operation (operator-provided)"
                    }
                },
                "required": ["operationId", "slotGeneration", "idempotencyKey"]
            }),
        ),
        tool_spec(
            "storage.projections.clear_backlog",
            "Clear the projection invalidation backlog for a specific projection and source (Proposal 087). Requires idempotency_key for MCP transport-level retry safety.",
            projection_clear_schema(),
        ),
        tool_spec(
            "storage.projections.clear_poison",
            "Clear the poison flag for a specific projection and source (Proposal 087). Requires idempotency_key for MCP transport-level retry safety.",
            projection_clear_schema(),
        ),
    ]
}

pub async fn execute(
    tool_name: &str,
    params: Value,
    pool: &PgPool,
    principal: &auth::Principal,
    request_id: Option<&str>,
) -> Result<Value> {
    execute_with_writer(
        tool_name,
        params,
        pool,
        None,
        principal,
        tokio_util::sync::CancellationToken::new(),
        request_id,
    )
    .await
}

pub async fn execute_with_writer(
    tool_name: &str,
    params: Value,
    pool: &PgPool,
    writer_heartbeat: Option<&DbWriterHeartbeat>,
    principal: &auth::Principal,
    cancel: tokio_util::sync::CancellationToken,
    request_id: Option<&str>,
) -> Result<Value> {
    match tool_name {
        "storage.health" => {
            let include_thresholds = params
                .get("includeThresholds")
                .and_then(Value::as_bool)
                .unwrap_or(true);
            let Ok(mut health) =
                db::repos::storage_health::storage_health_with_writer(pool, writer_heartbeat).await
            else {
                return Ok(typed_error(
                    "storage.health",
                    ERR_UNAVAILABLE,
                    "storage health query failed; database may be unavailable",
                    request_id,
                ));
            };
            if !include_thresholds {
                if let Some(obj) = health.as_object_mut() {
                    obj.remove("thresholds");
                }
            }
            if health
                .get("isStale")
                .and_then(Value::as_bool)
                .unwrap_or(false)
            {
                let mut err = typed_error(
                    "storage.health",
                    ERR_STALE,
                    "storage health is stale; no live DbWriter heartbeat is available",
                    request_id,
                );
                if let (Some(err_obj), Some(health_obj)) = (err.as_object_mut(), health.as_object())
                {
                    for key in [
                        "schemaVersion",
                        "updatedAt",
                        "rollout",
                        "projectionFreshness",
                        "p087EvaluatedMetrics",
                        "readPathMetrics",
                        "readPath",
                        "hotRead",
                    ] {
                        if let Some(value) = health_obj.get(key) {
                            err_obj.insert(key.to_string(), value.clone());
                        }
                    }
                }
                return Ok(err);
            }
            Ok(health)
        }
        "storage.write_pressure" => {
            let window_seconds = params
                .get("windowSeconds")
                .and_then(Value::as_i64)
                .unwrap_or(300)
                .clamp(30, 3600);
            let include_lanes = params
                .get("includeLanes")
                .and_then(Value::as_bool)
                .unwrap_or(true);
            let health =
                db::repos::storage_health::storage_health_with_writer(pool, writer_heartbeat)
                    .await?;
            let mut pressure = health["writePressure"].clone();
            if let Some(obj) = pressure.as_object_mut() {
                obj.insert("requestedWindowSeconds".into(), json!(window_seconds));
                obj.insert("includeLanes".into(), json!(include_lanes));
                if !include_lanes {
                    if let Some(payload) = obj
                        .get_mut("latestSnapshot")
                        .and_then(Value::as_object_mut)
                        .and_then(|s| s.get_mut("payload"))
                        .and_then(Value::as_object_mut)
                    {
                        payload.remove("lanes");
                    }
                }
                let age_ms = obj
                    .get("freshness")
                    .and_then(|f| f.get("ageMs"))
                    .and_then(Value::as_i64);
                if age_ms.is_some_and(|age| age > window_seconds * 1000) {
                    obj.insert("state".into(), json!("window_empty"));
                    obj.insert("latestSnapshot".into(), Value::Null);
                    if let Some(freshness) = obj.get_mut("freshness").and_then(Value::as_object_mut)
                    {
                        freshness.insert("state".into(), json!("stale"));
                    }
                }
            }
            Ok(pressure)
        }
        "storage.evidence_spool_summary" => {
            let run_id = params.get("runId").and_then(Value::as_str);
            let include_orphans = params
                .get("includeOrphans")
                .and_then(Value::as_bool)
                .unwrap_or(true);
            let mut summary =
                db::repos::storage_health::evidence_spool_summary_for_run(pool, run_id).await?;
            if let Some(obj) = summary.as_object_mut() {
                obj.insert("runId".into(), run_id.map_or(Value::Null, Value::from));
                obj.insert("includeOrphans".into(), json!(include_orphans));
                if !include_orphans {
                    for key in [
                        "orphanFiles",
                        "orphanBytes",
                        "recoveredFiles",
                        "checksumMismatchFiles",
                        "pendingDeleteFiles",
                    ] {
                        obj.remove(key);
                    }
                }
            }
            Ok(summary)
        }
        "storage.reconcile_evidence_orphans" => {
            if std::env::var("CHAINWORKS_STORAGE_MAINTENANCE_DISABLED")
                .ok()
                .as_deref()
                == Some("1")
            {
                return Ok(typed_error(
                    tool_name,
                    ERR_MAINTENANCE_DISABLED,
                    "storage maintenance is disabled by CHAINWORKS_STORAGE_MAINTENANCE_DISABLED",
                    request_id,
                ));
            }
            let dry_run = params
                .get("dryRun")
                .and_then(Value::as_bool)
                .unwrap_or(true);
            let max_files = params
                .get("maxFiles")
                .and_then(Value::as_u64)
                .unwrap_or(1000)
                .min(1000);
            let run_id = params.get("runId").and_then(Value::as_str);
            if !dry_run && run_id.is_none() {
                return Ok(typed_error(
                    tool_name,
                    ERR_INVALID_INPUT,
                    "runId is required for non-dry-run orphan reconciliation (P075-SEC-001): \
                     provide the run ID to scope the sweep",
                    request_id,
                ));
            }
            if !dry_run {
                anyhow::bail!(
                    "storage.reconcile_evidence_orphans non-dry-run is disabled until it has a P081 atomic MCP write unit"
                );
            }
            let Ok(artifact_root) = resolve_artifact_root() else {
                return Ok(typed_error(
                    tool_name,
                    ERR_MAINTENANCE_DISABLED,
                    "artifact root could not be resolved; set CHAINWORKS_META_ROOT",
                    request_id,
                ));
            };
            let report = db::evidence_spool::sweep_evidence_orphans(
                pool,
                &artifact_root,
                run_id,
                max_files,
                db::evidence_spool::SWEEP_DEFAULT_MAX_BYTES,
                dry_run,
            )
            .await?;
            Ok(json!({
                "dryRun": dry_run, "maxFiles": max_files,
                "scanned": report.scanned_files, "recovered": report.recovered_orphans,
                "alreadyIndexed": report.already_indexed, "skipped": report.skipped_files,
                "bytesRead": report.bytes_read, "truncated": report.truncated,
                "checksum_mismatch": 0, "scheduled_delete": 0, "errors": 0
            }))
        }
        "storage.maintenance.repair_slot" => {
            let op_id = params["operationId"].as_str().unwrap_or_default();
            let slot_gen_val = params.get("slotGeneration");
            let idempotency_key = params["idempotencyKey"].as_str().unwrap_or_default();
            if op_id.is_empty() || idempotency_key.is_empty() || slot_gen_val.is_none() {
                return Ok(typed_error(
                    tool_name,
                    ERR_INVALID_INPUT,
                    "operationId, idempotencyKey, and slotGeneration are required",
                    request_id,
                ));
            }
            let Some(slot_gen) = slot_gen_val.and_then(Value::as_i64) else {
                return Ok(typed_error(
                    tool_name,
                    ERR_INVALID_INPUT,
                    "slotGeneration must be a number",
                    request_id,
                ));
            };
            if slot_gen <= 0 {
                return Ok(typed_error(
                    tool_name,
                    ERR_INVALID_INPUT,
                    "slotGeneration must be a positive integer",
                    request_id,
                ));
            }

            let mcp_idempotency_key = crate::request_context::current_idempotency_key();
            let mcp_idempotency_request_hash =
                crate::request_context::current_idempotency_request_hash();
            let mcp_boundary_row_id = crate::request_context::current_boundary_row_id();
            match db::repos::maintenance::repair_slot_with_mcp_context(
                pool,
                idempotency_key,
                op_id,
                slot_gen,
                &principal.id,
                &principal.class.to_string(),
                crate::request_context::current_request_id().as_deref(),
                cancel,
                mcp_idempotency_key.as_deref(),
                mcp_idempotency_request_hash.as_deref(),
                mcp_boundary_row_id.as_deref(),
            )
            .await
            {
                Ok(result) => {
                    let mut payload = public_maintenance_operation(&result.operation);
                    payload["journal_id"] = json!(result.journal_id);
                    Ok(payload)
                }
                Err(e) => {
                    let (code, message) = repair_slot_public_error(&e);
                    Ok(typed_error(tool_name, code, message, request_id))
                }
            }
        }
        "storage.projections.clear_backlog" | "storage.projections.clear_poison" => {
            let projection_name = params["projectionName"].as_str().unwrap_or_default();
            let source_name = params["sourceName"].as_str().unwrap_or_default();
            if projection_name.is_empty() || source_name.is_empty() {
                return Ok(typed_error(
                    tool_name,
                    ERR_INVALID_INPUT,
                    "projectionName and sourceName are required",
                    request_id,
                ));
            }
            if projection_name.len() > PROJECTION_NAME_MAX_BYTES
                || source_name.len() > SOURCE_NAME_MAX_BYTES
            {
                return Ok(typed_error(
                    tool_name,
                    ERR_INVALID_INPUT,
                    "projectionName and sourceName must be at most 128 bytes",
                    request_id,
                ));
            }
            let principal_class = principal.class.to_string();
            let (idem_key, idem_hash, boundary_id) = (
                crate::request_context::current_idempotency_key(),
                crate::request_context::current_idempotency_request_hash(),
                crate::request_context::current_boundary_row_id(),
            );
            let journal_id = if tool_name == "storage.projections.clear_backlog" {
                db::repos::projection_invalidation::clear_backlog(
                    pool, projection_name, source_name, Some(&principal.id), Some(&principal_class),
                    request_id, idem_key.as_deref(), idem_hash.as_deref(), boundary_id.as_deref(),
                ).await?
            } else {
                db::repos::projection_invalidation::clear_poison(
                    pool, projection_name, source_name, Some(&principal.id), Some(&principal_class),
                    request_id, idem_key.as_deref(), idem_hash.as_deref(), boundary_id.as_deref(),
                ).await?
            };
            Ok(json!({ "success": true, "journal_id": journal_id }))
        }
        _ => Err(anyhow::anyhow!("Unknown storage tool: {tool_name}")),
    }
}

/// Resolve the artifact root from environment, never from client-supplied parameters.
///
/// Resolution order:
/// 1. `CHAINWORKS_META_ROOT` env var (canonical override used by the Swift app).
/// 2. `.chainworks` relative to the current working directory (dev fallback).
fn resolve_artifact_root() -> Result<PathBuf> {
    if let Ok(root) = std::env::var("CHAINWORKS_META_ROOT") {
        if !root.is_empty() {
            return Ok(PathBuf::from(root));
        }
    }
    Ok(PathBuf::from(".chainworks"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;
    use db::write_class::{ReplayPolicy, WriteClass, WriteLane, WriteOperation, WriteResult};

    async fn test_pool() -> sqlx::PgPool {
        crate::pg_fixture::registered("").await.unwrap()
    }

    fn op_principal() -> auth::Principal {
        auth::Principal::new("test-op", auth::PrincipalClass::Operator)
    }

    async fn exec_op(pool: &sqlx::PgPool, tool: &str, params: Value) -> Value {
        execute(tool, params, pool, &op_principal(), None)
            .await
            .unwrap()
    }

    async fn mem_exec(tool: &str, params: Value) -> Value {
        let pool = test_pool().await;
        exec_op(&pool, tool, params).await
    }

    fn assert_err_code(result: &Value, code: &str, tool: &str) {
        assert_eq!(result["error"], true);
        assert_eq!(result["errorCode"], code);
        assert_eq!(result["tool"], tool);
    }

    #[tokio::test]
    async fn storage_write_pressure_honors_include_lanes_and_window() {
        let pool = test_pool().await;
        let now = Utc::now();
        db::repos::storage_health::insert_write_pressure_snapshot(
            &pool,
            &db::repos::storage_health::StorageWritePressureSnapshot {
                id: "pressure-mcp".into(),
                window_start: now - chrono::Duration::seconds(60),
                window_end: now,
                payload_json: json!({
                    "lanes": {"critical_barrier": {"queueDepth": 1}},
                    "dbWriterWaitP95Ms": 4
                }),
                created_at: now,
            },
        )
        .await
        .unwrap();

        let payload = exec_op(
            &pool,
            "storage.write_pressure",
            json!({"windowSeconds": 30, "includeLanes": false}),
        )
        .await;
        assert_eq!(payload["requestedWindowSeconds"], 30);
        assert_eq!(payload["includeLanes"], false);
        assert!(payload["latestSnapshot"]["payload"]["lanes"].is_null());
    }

    #[tokio::test]
    async fn storage_health_reads_live_dbwriter_heartbeat_when_injected() {
        let pool = test_pool().await;
        let writer = db::writer::DbWriter::new(pool.clone());
        let result = writer
            .submit(
                WriteOperation {
                    class: WriteClass::A,
                    lane: WriteLane::CriticalBarrier,
                    operation_name: "mcp_storage_health_live_writer_test",
                    expected_rows: 1,
                    batchable: false,
                    barrier: true,
                    deadline: std::time::Duration::from_secs(5),
                    deadline_reason: None,
                    idempotency_key: "mcp-storage-health-live-writer".into(),
                    replay_policy: ReplayPolicy::NaturalKey,
                    observed_at: None,
                },
                |pool| async move {
                    let mut tx = db::pool::begin_immediate_with_retry(
                        &pool,
                        "mcp_storage_health_live_writer_test",
                    )
                    .await?;
                    sqlx::query(
                        "CREATE TEMP TABLE p075_mcp_storage_health_probe (id TEXT PRIMARY KEY) ON COMMIT DROP",
                    )
                    .execute(&mut *tx)
                    .await?;
                    sqlx::query(
                        "INSERT INTO p075_mcp_storage_health_probe (id) VALUES ('probe') ON CONFLICT(id) DO NOTHING",
                    )
                    .execute(&mut *tx)
                    .await?;
                    tx.commit().await?;
                    Ok(1)
                },
            )
            .await;
        assert_eq!(result, WriteResult::Committed);

        for _ in 0..30 {
            if writer.is_alive() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        assert!(writer.is_alive());

        let payload = execute_with_writer(
            "storage.health",
            json!({}),
            &pool,
            Some(&writer.heartbeat),
            &op_principal(),
            tokio_util::sync::CancellationToken::new(),
            None,
        )
        .await
        .unwrap();
        assert_eq!(payload["writer"]["alive"], true);
        assert_eq!(payload["isStale"], false);
        assert!(payload["writer"]["lastHeartbeatAt"].as_str().is_some());
        assert!(payload["writer"]["lastDrainAt"].as_str().is_some());
        for k in [
            "writeLockWaitP50Ms",
            "writeLockWaitP95Ms",
            "transactionDurationP95Ms",
        ] {
            assert!(payload["writer"][k].as_u64().is_some());
        }
    }

    #[tokio::test]
    async fn reconcile_evidence_orphans_returns_invalid_input_when_run_id_missing() {
        let pool = test_pool().await;
        let result = exec_op(&pool, "storage.reconcile_evidence_orphans", json!({"dryRun": false})).await;
        assert_err_code(&result, super::ERR_INVALID_INPUT, "storage.reconcile_evidence_orphans");
    }

    #[tokio::test]
    async fn reconcile_evidence_orphans_dry_run_without_run_id_is_permitted() {
        let pool = test_pool().await;
        let dir = tempfile::TempDir::new().unwrap();
        std::env::set_var("CHAINWORKS_META_ROOT", dir.path().to_str().unwrap());
        let result = exec_op(&pool, "storage.reconcile_evidence_orphans", json!({"dryRun": true, "maxFiles": 1})).await;
        std::env::remove_var("CHAINWORKS_META_ROOT");
        assert_ne!(result["error"], true);
        assert!(result.get("scanned").is_some());
    }

    #[tokio::test]
    async fn storage_health_returns_typed_stale_error_when_is_stale_true() {
        let result = mem_exec("storage.health", json!({})).await;
        assert_err_code(&result, super::ERR_STALE, "storage.health");
        assert!(result.get("hotRead").is_some());
    }

    #[tokio::test]
    async fn proposal_087_storage_health_wire_compatibility() {
        let pool = test_pool().await;
        let result = exec_op(&pool, "storage.health", json!({})).await;
        assert!(result["rollout"]
            .get("p087_storage_tiering_status")
            .is_some());
        assert!(result["rollout"]
            .get("p087_restart_reaper_last_run")
            .is_some());
        let metrics = result["p087EvaluatedMetrics"].as_array().expect("metrics");
        assert!(!metrics.is_empty());
        assert!(metrics
            .iter()
            .any(|m| m["metric"] == "mcp_hot_read_violation_total"));
        assert!(result.get("projectionFreshness").is_some());
    }

    #[tokio::test]
    async fn proposal_087_repair_slot_redacts_internal_operation_ids() {
        let result = mem_exec(
            "storage.maintenance.repair_slot",
            json!({
                "operationId": "p087-secret-operation-id",
                "slotGeneration": 7,
                "idempotencyKey": "p087-redaction-idem"
            }),
        )
        .await;
        assert_eq!(result["error"], true);
        assert!(result["errorCode"].as_str().is_some());
        let msg = result["message"].as_str().unwrap_or_default();
        assert!(!msg.contains("p087-secret-operation-id"));
        assert!(!msg.contains("maintenance_operations") && !msg.contains("SQL"));
    }

    #[tokio::test]
    async fn proposal_087_repair_slot_success_returns_public_dto() {
        let pool = test_pool().await;
        let now = chrono::Utc::now().timestamp_millis();
        sqlx::query(
            "INSERT INTO maintenance_operations (id, operation_kind, status, idempotency_key, slot_generation, metadata_json, created_at_ms, updated_at_ms) VALUES ('p087-sensitive-target-op', 'projection_rebuild', 'completed', 'target-secret-idempotency-key', 7, '{\"internal\":\"metadata\"}', $1, $2)",
        )
        .bind(now)
        .bind(now)
        .execute(&pool)
        .await
        .unwrap();
        let result = exec_op(
            &pool,
            "storage.maintenance.repair_slot",
            json!({
                "operationId": "p087-sensitive-target-op",
                "slotGeneration": 7,
                "idempotencyKey": "repair-secret-idempotency-key"
            }),
        )
        .await;
        let rendered = result.to_string();
        assert_eq!(result["operationKind"], "projection_rebuild");
        assert!(result["operationId"]
            .as_str()
            .unwrap()
            .starts_with("maintenance_operation:"));
        for forbidden in [
            "p087-sensitive-target-op",
            "target-secret-idempotency-key",
            "repair-secret-idempotency-key",
            "metadata",
        ] {
            assert!(!rendered.contains(forbidden));
        }
        assert!(result.get("idempotencyKey").is_none());
        assert!(result.get("metadata_json").is_none());
    }

    #[tokio::test]
    async fn proposal_087_repair_slot_invalid_inputs_return_typed_errors() {
        let pool = crate::pg_fixture::open("").await.unwrap();
        for params in [
            json!({ "operationId": "op", "idempotencyKey": "idem" }),
            json!({ "operationId": "op", "slotGeneration": "three", "idempotencyKey": "idem" }),
            json!({ "operationId": "op", "slotGeneration": 3, "idempotencyKey": "" }),
        ] {
            let result = exec_op(&pool, "storage.maintenance.repair_slot", params).await;
            assert_err_code(&result, ERR_INVALID_INPUT, "storage.maintenance.repair_slot");
            let msg = result["message"].as_str().unwrap_or_default();
            assert!(!msg.contains("maintenance_operations") && !msg.contains("SQL"));
        }
    }

    #[tokio::test]
    async fn reconcile_evidence_orphans_returns_maintenance_disabled_when_kill_switch_set() {
        let pool = test_pool().await;
        std::env::set_var("CHAINWORKS_STORAGE_MAINTENANCE_DISABLED", "1");
        let result = exec_op(&pool, "storage.reconcile_evidence_orphans", json!({"dryRun": true})).await;
        std::env::remove_var("CHAINWORKS_STORAGE_MAINTENANCE_DISABLED");
        assert_err_code(&result, super::ERR_MAINTENANCE_DISABLED, "storage.reconcile_evidence_orphans");
    }

    #[tokio::test]
    async fn proposal_087_clear_backlog_executes_with_success() {
        let result = mem_exec(
            "storage.projections.clear_backlog",
            json!({ "projectionName": "p087-test-proj", "sourceName": "p087-test-src" }),
        )
        .await;
        assert_eq!(result["success"], true);
    }

    #[tokio::test]
    async fn proposal_087_clear_poison_executes_with_success() {
        let result = mem_exec(
            "storage.projections.clear_poison",
            json!({ "projectionName": "p087-test-proj", "sourceName": "p087-test-src" }),
        )
        .await;
        assert_eq!(result["success"], true);
    }

    #[test]
    fn typed_error_helper_produces_correct_shape() {
        let err = super::typed_error(
            "storage.health",
            super::ERR_UNAVAILABLE,
            "db down",
            Some("req-123"),
        );
        assert_eq!(err["error"], true);
        assert_eq!(err["errorCode"], "unavailable");
        assert_eq!(err["tool"], "storage.health");
        assert_eq!(err["requestId"], "req-123");
        assert!(err["message"].as_str().is_some());

        assert_eq!(
            super::typed_error(
                "storage.health",
                super::ERR_UNAUTHORIZED,
                "no capability",
                None
            )["errorCode"],
            "unauthorized"
        );
        let err2 = super::typed_error(
            "storage.reconcile_evidence_orphans",
            super::ERR_MAINTENANCE_DISABLED,
            "kill switch active",
            Some("req-456"),
        );
        assert_eq!(err2["errorCode"], "maintenance_disabled");
        assert_eq!(err2["requestId"], "req-456");
    }

    #[tokio::test]
    async fn evidence_spool_summary_honors_run_filter_and_orphan_flag() {
        let pool = test_pool().await;
        let dir = tempfile::TempDir::new().unwrap();
        let output = db::evidence_spool::write_spool_file(
            dir.path(),
            "run-mcp-a",
            "evidence/runs/run-mcp-a/stages/s/agents/a/transcripts/t.txt",
            b"transcript",
        )
        .await
        .unwrap();
        db::repos::evidence_spool_refs::insert_idempotent(
            &pool,
            &db::repos::evidence_spool_refs::EvidenceSpoolRef {
                id: "evsp-mcp-a".into(),
                metadata_version: 1,
                run_id: "run-mcp-a".into(),
                stage_execution_id: None,
                stage_id: Some("s".into()),
                agent_execution_id: None,
                agent_id: Some("a".into()),
                kind: db::repos::evidence_spool_refs::EvidenceKind::Transcript,
                relative_path: output.relative_path,
                size_bytes: output.size_bytes as i64,
                checksum_algorithm: "sha256".into(),
                checksum: output.checksum,
                producer_operation: "p075_evidence_spool_ref_insert_idempotent".into(),
                content_type: None,
                summary_json: None,
                created_at: Utc::now(),
                status: db::repos::evidence_spool_refs::EvidenceSpoolRefStatus::Available,
            },
        )
        .await
        .unwrap();

        let payload = exec_op(
            &pool,
            "storage.evidence_spool_summary",
            json!({"runId": "run-mcp-a", "includeOrphans": false}),
        )
        .await;
        assert_eq!(payload["runId"], "run-mcp-a");
        assert_eq!(payload["includeOrphans"], false);
        assert_eq!(payload["metadataRowsTotal"], 1);
        assert!(payload.get("orphanFiles").is_none());
    }
}
