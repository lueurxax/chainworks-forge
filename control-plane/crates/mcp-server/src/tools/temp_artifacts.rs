use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::Result;
use chrono::Utc;
use serde_json::json;

use crate::protocol::McpTool;
use crate::tools::scanner::{
    assemble_scan_dto, scan_diagnostic_test_root, scan_multi_root, ScanPermitError, ScanRootTarget,
};
use domain::temp_artifact_inventory::{
    validate_inventory_limit, validate_inventory_timeout_ms, validate_run_id,
    validate_test_root_override, InventoryErrorCode, InventoryMode, InventoryStatus, RootKind,
    TempArtifactInventoryPayload, PATH_HASH_HEX_LEN, PATH_HASH_SHORT_MAX_LEN,
    PATH_HASH_SHORT_MIN_LEN,
};

/// Scope selector parsed from the request. Exactly one must be present for enabled modes.
#[derive(Clone)]
enum ScopeSelector {
    RunId(String),
    WorkspaceContext(PathBuf),
}

pub fn tool_specs() -> Vec<McpTool> {
    vec![McpTool {
        name: "temp_artifacts.inventory.preview".to_string(),
        description:
            "Read-only advisory temporary artifact inventory preview. Returns disabled readback \
             when CHAINWORKS_TEMP_ARTIFACT_INVENTORY_MODE=disabled (the default). Filesystem \
             scanning occurs in hidden_readback and operator_visible modes. No deletion, cleanup, \
             mutation, or persistence occurs in any mode."
                .to_string(),
        input_schema: json!({
            "type": "object",
            "properties": {
                "run_id": {
                    "type": "string",
                    "description": "Run ID to scope the inventory preview."
                },
                "workspace_context": {
                    "type": "object",
                    "description": "Workspace-scoped inventory preview. Exactly one of run_id or workspace_context is required in enabled modes.",
                    "properties": {
                        "workspace_root": {
                            "type": "string",
                            "description": "Absolute workspace root. Only known Chainworks-managed descendants are inventoried."
                        }
                    },
                    "required": ["workspace_root"],
                    "additionalProperties": false
                },
                "limit": {
                    "type": "integer",
                    "description": "Maximum rows to return (0-500). Default 500.",
                    "minimum": 0,
                    "maximum": 500,
                    "default": 500
                },
                "timeout_ms": {
                    "type": "integer",
                    "description": "Total request deadline in milliseconds including queue wait (1-5000). Default 5000.",
                    "minimum": 1,
                    "maximum": 5000,
                    "default": 5000
                },
                "include_dry_run": {
                    "type": "boolean",
                    "description": "Include advisory dry-run recommendation fields. Default true.",
                    "default": true
                },
                "test_root_override": {
                    "type": "string",
                    "description": "Diagnostic test root override. Accepted only when diagnostic test-root mode is enabled and caller is authorized. Absolute path only; no traversal, no tilde, maximum 4096 UTF-8 bytes."
                }
            },
            "oneOf": [
                {"required": ["run_id"], "not": {"required": ["workspace_context"]}},
                {"required": ["workspace_context"], "not": {"required": ["run_id"]}}
            ],
            "additionalProperties": false
        }),
        output_schema: Some(json!({
            "type": "object",
            "properties": {
                "schema_version": {"type": "string"},
                "status": {"type": "string"},
                "enabled_state": {"type": "string"},
                "mode": {"type": "string"},
                "disabled_reason_code": {"type": ["string", "null"]},
                "generated_at": {"type": "string"},
                "limits_applied": {
                    "type": "object",
                    "properties": {
                        "limit": {"type": "integer"},
                        "timeout_ms": {"type": "integer"},
                        "scan_deadline_at": {"type": ["string", "null"]},
                        "queue_wait_ms": {"type": "integer"}
                    },
                    "required": ["limit", "timeout_ms", "scan_deadline_at", "queue_wait_ms"],
                    "additionalProperties": false
                },
                "summary": {
                    "type": "object",
                    "properties": {
                        "artifact_tree_count": {"type": "integer"},
                        "estimated_bytes": {"type": "string", "pattern": "^(0|[1-9][0-9]*)$"},
                        "active_or_recent_count": {"type": "integer"},
                        "terminal_candidate_count": {"type": "integer"},
                        "orphan_candidate_count": {"type": "integer"},
                        "legacy_unmanaged_count": {"type": "integer"},
                        "scan_error_count": {"type": "integer"},
                        "dry_run_candidate_count": {"type": "integer"},
                        "truncated": {"type": "boolean"},
                        "queue_wait_ms": {"type": "integer"}
                    },
                    "required": [
                        "artifact_tree_count", "estimated_bytes", "active_or_recent_count",
                        "terminal_candidate_count", "orphan_candidate_count",
                        "legacy_unmanaged_count", "scan_error_count",
                        "dry_run_candidate_count", "truncated", "queue_wait_ms"
                    ]
                },
                "rows": {
                    "type": "array",
                    "items": {
                        "type": "object",
                        "properties": {
                            "path_display": {"type": "string"},
                            "path_hash": {"type": "string"},
                            "path_hash_short": {"type": "string"},
                            "correlation_key": {"type": "string"},
                            "root_kind": {"type": "string"},
                            "artifact_kind": {"type": "string"},
                            "manifest_state": {"type": "string"},
                            "lifecycle_classification": {"type": "string"},
                            "dry_run_recommendation": {"type": ["string", "null"]},
                            "estimated_size_bytes": {"type": "string", "pattern": "^(0|[1-9][0-9]*)$"},
                            "last_touched_at": {"type": ["string", "null"]},
                            "active_process_evidence": {"type": ["string", "null"]},
                            "owner": {"type": ["string", "null"]},
                            "owner_inference": {"type": ["string", "null"]},
                            "status_token": {"type": "string"},
                            "generated_at": {"type": "string"},
                            "partial_errors": {"type": "array", "items": {"type": "string"}}
                        },
                        "required": [
                            "path_display", "path_hash", "path_hash_short", "correlation_key",
                            "root_kind", "artifact_kind", "lifecycle_classification",
                            "estimated_size_bytes", "status_token", "generated_at"
                        ]
                    }
                },
                "errors": {
                    "type": "array",
                    "items": {
                        "type": "object",
                        "properties": {
                            "code": {"type": "string"},
                            "message": {"type": "string"},
                            "root_kind": {"type": ["string", "null"]}
                        },
                        "required": ["code", "message"]
                    }
                },
                "dry_run": {"type": ["object", "null"]},
                "mutation_guard": {
                    "type": "object",
                    "properties": {
                        "status": {"type": "string"},
                        "checked_at": {"type": "string"},
                        "no_delete": {"type": "boolean"},
                        "no_prune": {"type": "boolean"},
                        "no_chmod": {"type": "boolean"},
                        "no_persist": {"type": "boolean"},
                        "no_retry": {"type": "boolean"}
                    },
                    "required": ["status", "checked_at", "no_delete", "no_prune", "no_chmod", "no_persist", "no_retry"]
                }
            },
            "required": [
                "schema_version", "status", "enabled_state", "mode", "disabled_reason_code",
                "generated_at", "limits_applied", "summary", "rows", "errors",
                "dry_run", "mutation_guard"
            ],
            "additionalProperties": false
        })),
    }]
}

/// Returns the current inventory mode from the daemon process-start environment.
pub fn current_inventory_mode() -> InventoryMode {
    domain::temp_artifact_inventory::current_inventory_mode()
}

fn serialize_payload(payload: TempArtifactInventoryPayload) -> serde_json::Value {
    serde_json::to_value(payload).expect("canonical payload must serialize")
}

fn error_payload(code: InventoryErrorCode, include_dry_run: bool) -> serde_json::Value {
    serialize_payload(TempArtifactInventoryPayload::error(
        current_inventory_mode(),
        code,
        include_dry_run,
        false,
    ))
}

fn disabled_payload(include_dry_run: bool) -> serde_json::Value {
    serialize_payload(TempArtifactInventoryPayload::disabled(
        current_inventory_mode(),
        include_dry_run,
    ))
}

fn timeout_payload(include_dry_run: bool) -> serde_json::Value {
    serialize_payload(TempArtifactInventoryPayload::timeout(
        current_inventory_mode(),
        include_dry_run,
    ))
}

fn resource_exhausted_payload(include_dry_run: bool) -> serde_json::Value {
    serialize_payload(TempArtifactInventoryPayload::resource_exhausted(
        current_inventory_mode(),
        include_dry_run,
    ))
}

/// Returns the configured diagnostic test-root allowlist from the daemon environment.
pub fn load_diagnostic_test_roots() -> Vec<PathBuf> {
    std::env::var("CHAINWORKS_TEMP_ARTIFACT_DIAGNOSTIC_TEST_ROOTS")
        .unwrap_or_default()
        .split(':')
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .collect()
}

/// Resolves `override_path` to a canonical contained `PathBuf` within the *same*
/// matched diagnostic allowlist root (SEC-P089-002).
fn resolve_contained_test_root(override_path: &str) -> Option<PathBuf> {
    let allowlist = load_diagnostic_test_roots();
    let override_pb = PathBuf::from(override_path);
    let matched_root = allowlist
        .iter()
        .find(|root| override_pb.starts_with(root))?;
    match std::fs::canonicalize(&override_pb) {
        Ok(canonical) => {
            let canonical_root =
                std::fs::canonicalize(matched_root).unwrap_or_else(|_| matched_root.clone());
            canonical.starts_with(&canonical_root).then_some(canonical)
        }
        Err(_) => Some(override_pb),
    }
}

fn discover_run_scoped_roots(run_id: &str) -> Vec<ScanRootTarget> {
    let mut roots = Vec::new();
    if let Some(meta_root) = resolve_meta_root() {
        let runs_root = meta_root.join("runs");
        if let Ok(canonical_runs_root) = std::fs::canonicalize(&runs_root) {
            if let Ok(canonical_run_dir) = std::fs::canonicalize(canonical_runs_root.join(run_id)) {
                if canonical_run_dir.starts_with(&canonical_runs_root) && canonical_run_dir.is_dir()
                {
                    roots.push(ScanRootTarget {
                        path: canonical_run_dir,
                        root_kind: RootKind::RunMetaRoot,
                    });
                }
            }
        }
        if meta_root.file_name().and_then(|n| n.to_str()) == Some(".chainworks") {
            if let Some(workspace_root) = meta_root.parent().and_then(canonicalize_managed_root) {
                roots.extend(discover_workspace_common_roots(&workspace_root));
            }
        }
    }
    roots.extend(discover_managed_and_legacy_roots());
    roots
}

fn discover_workspace_scoped_roots(workspace_root: &Path) -> Vec<ScanRootTarget> {
    let mut roots = canonicalize_managed_root(&workspace_root.join(".chainworks").join("runs"))
        .filter(|c| c.starts_with(workspace_root))
        .map(|path| {
            vec![ScanRootTarget {
                path,
                root_kind: RootKind::RunMetaRoot,
            }]
        })
        .unwrap_or_default();
    roots.extend(discover_workspace_common_roots(workspace_root));
    roots.extend(discover_managed_and_legacy_roots());
    roots
}

fn discover_workspace_common_roots(workspace_root: &Path) -> Vec<ScanRootTarget> {
    [
        (
            workspace_root.join(".chainworks").join("cargo-target"),
            RootKind::ControlPlaneCache,
        ),
        (
            workspace_root.join(".forge-codex-acp"),
            RootKind::ProviderHomeCopy,
        ),
        (
            workspace_root.join(".chainworks").join("tmp"),
            RootKind::LegacyChainworksTmp,
        ),
    ]
    .into_iter()
    .filter_map(|(path, root_kind)| {
        canonicalize_managed_root(&path)
            .filter(|c| c.starts_with(workspace_root))
            .map(|canonical| ScanRootTarget {
                path: canonical,
                root_kind,
            })
    })
    .collect()
}

fn discover_managed_and_legacy_roots() -> Vec<ScanRootTarget> {
    let candidates = [
        (
            std::env::var_os("CHAINWORKS_TEMP_ARTIFACT_CONTROL_PLANE_CACHE_ROOT")
                .map(PathBuf::from)
                .or_else(|| Some(acp::adapters::chainworks_cache_root())),
            RootKind::ControlPlaneCache,
        ),
        (
            std::env::var_os("CHAINWORKS_TEMP_ARTIFACT_PROVIDER_HOME_FALLBACK_ROOT")
                .map(PathBuf::from)
                .or_else(|| Some(std::env::temp_dir().join("forge-codex-acp"))),
            RootKind::ProviderHomeCopy,
        ),
        (
            std::env::var_os("CHAINWORKS_TEMP_ARTIFACT_LEGACY_TMP_ROOT")
                .map(PathBuf::from)
                .or_else(|| {
                    std::env::var_os("HOME")
                        .map(|h| PathBuf::from(h).join(".chainworks").join("tmp"))
                }),
            RootKind::LegacyChainworksTmp,
        ),
    ];
    candidates
        .into_iter()
        .filter_map(|(opt_path, root_kind)| {
            opt_path
                .as_deref()
                .and_then(canonicalize_managed_root)
                .map(|path| ScanRootTarget { path, root_kind })
        })
        .collect()
}

fn canonicalize_managed_root(path: &Path) -> Option<PathBuf> {
    path.is_dir().then(|| std::fs::canonicalize(path).ok())?
}

pub async fn execute(
    tool_name: &str,
    params: serde_json::Value,
    principal: &auth::Principal,
) -> Result<serde_json::Value> {
    match tool_name {
        "temp_artifacts.inventory.preview" => {
            let dto = execute_inventory_preview(params, principal).await?;
            Ok(record_and_enforce_lane_parity("mcp", &dto))
        }
        _ => Err(anyhow::anyhow!("Unknown temp_artifacts tool: {tool_name}")),
    }
}

/// Returns the canonical P089 inventory DTO for the run-scoped MCP resource lane.
pub async fn inventory_preview_for_run_resource(
    run_id: &str,
    principal: &auth::Principal,
) -> Result<serde_json::Value> {
    let dto = execute_inventory_preview(
        json!({ "run_id": run_id, "include_dry_run": true }),
        principal,
    )
    .await?;
    Ok(record_and_enforce_lane_parity("mcp", &dto))
}

/// Public entry point for GraphQL readback parity.
pub async fn inventory_preview(
    params: serde_json::Value,
    principal: &auth::Principal,
) -> Result<serde_json::Value> {
    let dto = execute_inventory_preview(params, principal).await?;
    Ok(record_and_enforce_lane_parity("graphql", &dto))
}

/// Same scan path as `inventory_preview`, without recording a lane-parity verdict
/// (callers like `run_report` / `release_receipt` record their own lane verdict).
pub(crate) async fn inventory_preview_raw(
    params: serde_json::Value,
    principal: &auth::Principal,
) -> Result<serde_json::Value> {
    execute_inventory_preview(params, principal).await
}

/// Adapts `inventory_preview` to `TempArtifactInventoryBackend` for GraphQL.
pub struct McpTempArtifactInventoryBackend;

#[async_trait::async_trait]
impl graphql_server::types::temp_artifact_inventory::TempArtifactInventoryBackend
    for McpTempArtifactInventoryBackend
{
    async fn inventory_preview(
        &self,
        params: serde_json::Value,
        principal: &auth::Principal,
    ) -> Result<serde_json::Value> {
        inventory_preview(params, principal).await
    }
}

fn parse_optional_i32(params: &serde_json::Value, key: &str, default: i32) -> Result<i32, ()> {
    match params.get(key) {
        None | Some(serde_json::Value::Null) => Ok(default),
        Some(v) => v.as_i64().and_then(|n| i32::try_from(n).ok()).ok_or(()),
    }
}

async fn execute_inventory_preview(
    params: serde_json::Value,
    principal: &auth::Principal,
) -> Result<serde_json::Value> {
    let include_dry_run = match params.get("include_dry_run") {
        None | Some(serde_json::Value::Null) => true,
        Some(serde_json::Value::Bool(b)) => *b,
        Some(_) => return Ok(error_payload(InventoryErrorCode::Unknown, true)),
    };

    let Ok(limit) = parse_optional_i32(&params, "limit", 500) else {
        return Ok(error_payload(InventoryErrorCode::Unknown, include_dry_run));
    };
    let Ok(timeout_ms) = parse_optional_i32(&params, "timeout_ms", 5000) else {
        return Ok(error_payload(InventoryErrorCode::Unknown, include_dry_run));
    };
    if validate_inventory_limit(limit).is_err()
        || validate_inventory_timeout_ms(timeout_ms).is_err()
    {
        return Ok(error_payload(InventoryErrorCode::Unknown, include_dry_run));
    }

    let test_root_override_str: Option<String> = match params.get("test_root_override") {
        None | Some(serde_json::Value::Null) => None,
        Some(serde_json::Value::String(s)) => Some(s.clone()),
        Some(_) => return Ok(error_payload(InventoryErrorCode::Unknown, include_dry_run)),
    };

    // Disabled kill switch short-circuits before any filesystem, auth, or override check (SEC-P089-010).
    let mode = current_inventory_mode();
    if mode == InventoryMode::Disabled {
        return Ok(disabled_payload(include_dry_run));
    }

    let request_started = Instant::now();
    let scan_deadline_at =
        (Utc::now() + chrono::Duration::milliseconds(timeout_ms as i64)).to_rfc3339();
    let deadline = request_started + Duration::from_millis(timeout_ms as u64);
    let caller_class = auth::derive_caller_class_for_mcp(principal);

    let test_root_override_validated = match test_root_override_str.as_deref() {
        Some(override_str) => {
            if validate_test_root_override(override_str).is_err()
                || !matches!(
                    caller_class,
                    auth::CallerClass::Automation | auth::CallerClass::DeveloperBreakGlass
                )
            {
                return Ok(error_payload(
                    InventoryErrorCode::InvalidRootOverride,
                    include_dry_run,
                ));
            }
            Some(override_str.to_string())
        }
        None => None,
    };

    let Ok(scope_shape) = parse_scope_shape(&params) else {
        return Ok(error_payload(InventoryErrorCode::Unknown, include_dry_run));
    };

    let context_key = match &scope_shape {
        ScopeShape::RunId(id) => format!("run:{id}"),
        ScopeShape::WorkspaceContext(raw_root) => {
            let hash = domain::temp_artifact_inventory::compute_path_hash(
                raw_root.as_bytes(),
                RootKind::Unknown,
            );
            format!("workspace:{}", &hash[..12])
        }
    };

    // Acquire permit BEFORE any canonicalize/is_dir filesystem work (SEC-P089-HIGH-001).
    let permit = match crate::tools::scanner::ScanPermitGuard::try_acquire(&context_key) {
        Ok(g) => g,
        Err(ScanPermitError::ResourceExhausted) => {
            db::metrics::record_p089_scan_rejected("resource_exhausted", mode.as_str());
            return Ok(resource_exhausted_payload(include_dry_run));
        }
    };
    let queue_wait_ms = request_started.elapsed().as_millis().min(u64::MAX as u128) as u64;
    db::metrics::record_p089_queue_wait(mode.as_str(), queue_wait_ms);

    let remaining_before_resolve = deadline.saturating_duration_since(Instant::now());
    let mut resolve_handle = tokio::task::spawn_blocking(move || {
        let resolved = resolve_scope_and_override(scope_shape, test_root_override_validated);
        (permit, resolved)
    });
    let (permit, resolved) = tokio::select! {
        joined = &mut resolve_handle => match joined {
            Ok(pair) => pair,
            Err(e) => return Err(anyhow::anyhow!("scope/override resolution task panicked: {e}")),
        },
        _ = tokio::time::sleep(remaining_before_resolve) => {
            record_reclaim_on_finish(resolve_handle);
            return Ok(timeout_payload(include_dry_run));
        }
    };
    let (scope, test_root_override_path) = match resolved {
        Ok(pair) => pair,
        Err(code) => {
            drop(permit);
            return Ok(error_payload(code, include_dry_run));
        }
    };

    run_hidden_readback_scan(
        scope,
        test_root_override_path,
        limit,
        include_dry_run,
        request_started,
        deadline,
        scan_deadline_at,
        timeout_ms,
        permit,
        queue_wait_ms,
    )
    .await
}

fn record_reclaim_on_finish<T: Send + 'static>(handle: tokio::task::JoinHandle<T>) {
    tokio::spawn(async move {
        let _ = handle.await;
        db::metrics::record_p089_permit_reclaimed("context", "timeout");
        db::metrics::record_p089_permit_reclaimed("global", "timeout");
    });
}

enum ScopeShape {
    RunId(String),
    WorkspaceContext(String),
}

fn parse_scope_shape(params: &serde_json::Value) -> Result<ScopeShape, ()> {
    let has_run_id = params.get("run_id").is_some_and(|v| !v.is_null());
    let has_workspace = params
        .get("workspace_context")
        .is_some_and(|v| !v.is_null());

    match (has_run_id, has_workspace) {
        (true, false) => {
            let id = params["run_id"]
                .as_str()
                .filter(|s| !s.is_empty())
                .ok_or(())?;
            validate_run_id(id)?;
            Ok(ScopeShape::RunId(id.to_string()))
        }
        (false, true) => {
            let workspace_root = params["workspace_context"]
                .as_object()
                .filter(|obj| obj.len() == 1)
                .and_then(|obj| obj.get("workspace_root"))
                .and_then(serde_json::Value::as_str)
                .ok_or(())?;
            validate_test_root_override(workspace_root).map_err(|_| ())?;
            Ok(ScopeShape::WorkspaceContext(workspace_root.to_string()))
        }
        _ => Err(()),
    }
}

fn resolve_scope_and_override(
    scope_shape: ScopeShape,
    test_root_override_validated: Option<String>,
) -> Result<(ScopeSelector, Option<PathBuf>), InventoryErrorCode> {
    let test_root_override_path = match test_root_override_validated {
        Some(override_str) => match resolve_contained_test_root(&override_str) {
            Some(p) => Some(p),
            None => return Err(InventoryErrorCode::InvalidRootOverride),
        },
        None => None,
    };
    let scope = match scope_shape {
        ScopeShape::RunId(id) => ScopeSelector::RunId(id),
        ScopeShape::WorkspaceContext(workspace_root) => {
            let canonical =
                std::fs::canonicalize(&workspace_root).map_err(|_| InventoryErrorCode::Unknown)?;
            if !canonical.is_dir() {
                return Err(InventoryErrorCode::Unknown);
            }
            ScopeSelector::WorkspaceContext(canonical)
        }
    };
    Ok((scope, test_root_override_path))
}

#[allow(clippy::too_many_arguments)]
async fn run_hidden_readback_scan(
    scope: ScopeSelector,
    test_root_override: Option<PathBuf>,
    limit: i32,
    include_dry_run: bool,
    request_started: Instant,
    deadline: Instant,
    scan_deadline_at: String,
    timeout_ms: i32,
    permit: crate::tools::scanner::ScanPermitGuard,
    queue_wait_ms: u64,
) -> Result<serde_json::Value> {
    let cancelled = Arc::new(AtomicBool::new(false));

    struct AbortScanOnDrop {
        cancelled: Arc<AtomicBool>,
        armed: bool,
    }
    impl Drop for AbortScanOnDrop {
        fn drop(&mut self) {
            if self.armed {
                self.cancelled.store(true, Ordering::Release);
                db::metrics::record_p089_cancel("transport_close", "cancelled");
            }
        }
    }

    let cancelled_clone = Arc::clone(&cancelled);
    let mut handle = tokio::task::spawn_blocking(move || {
        let result = if let Some(override_path) = test_root_override {
            let target = ScanRootTarget {
                path: override_path,
                root_kind: RootKind::DiagnosticTestRoot,
            };
            scan_diagnostic_test_root(&target, limit as usize, deadline, &cancelled_clone)
        } else {
            let roots = match &scope {
                ScopeSelector::RunId(run_id) => discover_run_scoped_roots(run_id),
                ScopeSelector::WorkspaceContext(ws) => discover_workspace_scoped_roots(ws),
            };
            scan_multi_root(&roots, limit as usize, deadline, &cancelled_clone)
        };
        (permit, result)
    });

    let mut abort_guard = AbortScanOnDrop {
        cancelled: Arc::clone(&cancelled),
        armed: true,
    };
    let remaining = deadline.saturating_duration_since(Instant::now());
    let mode = current_inventory_mode();
    let result = tokio::select! {
        joined = &mut handle => {
            abort_guard.armed = false;
            match joined {
                Ok((_permit, result)) => result,
                Err(e) => return Err(anyhow::anyhow!("scan task panicked: {e}")),
            }
        }
        _ = tokio::time::sleep(remaining) => {
            abort_guard.cancelled.store(true, Ordering::Release);
            abort_guard.armed = false;
            record_reclaim_on_finish(handle);
            let dto = timeout_payload(include_dry_run);
            record_scan_metrics(&dto, mode, request_started.elapsed());
            return Ok(dto);
        }
    };

    let dto = assemble_scan_dto(
        result,
        include_dry_run,
        limit,
        timeout_ms,
        queue_wait_ms,
        Some(scan_deadline_at),
        mode,
    );
    record_scan_metrics(&dto, mode, request_started.elapsed());
    Ok(dto)
}

fn record_scan_metrics(dto: &serde_json::Value, mode: InventoryMode, duration: Duration) {
    let status = dto
        .get("status")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("unknown");
    let mut root_kinds = std::collections::BTreeSet::new();
    if let Some(rows) = dto.get("rows").and_then(serde_json::Value::as_array) {
        for row in rows {
            let rk = row
                .get("root_kind")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("unknown");
            root_kinds.insert(rk);
            let bytes = row
                .get("estimated_size_bytes")
                .and_then(serde_json::Value::as_str)
                .and_then(|v| v.parse::<u64>().ok())
                .unwrap_or(0);
            db::metrics::record_p089_inventory_row(
                rk,
                row.get("manifest_state")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or("unknown"),
                row.get("lifecycle_classification")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or("unknown"),
                row.get("artifact_kind")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or("unknown"),
                bytes,
            );
            if let Some(rec) = row
                .get("dry_run_recommendation")
                .and_then(serde_json::Value::as_str)
            {
                db::metrics::record_p089_dry_run_recommendation(rec);
            }
        }
    }
    if let Some(errors) = dto.get("errors").and_then(serde_json::Value::as_array) {
        for error in errors {
            let rk = error
                .get("root_kind")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("unknown");
            root_kinds.insert(rk);
            db::metrics::record_p089_scan_error(
                error
                    .get("code")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or("unknown"),
                rk,
                mode.as_str(),
            );
        }
    }
    if root_kinds.is_empty() {
        root_kinds.insert("unknown");
    }
    let duration_ms = duration.as_millis().min(u64::MAX as u128) as u64;
    for rk in root_kinds {
        db::metrics::record_p089_inventory_scan(status, rk, mode.as_str(), duration_ms);
    }
    if status == InventoryStatus::Timeout.as_str() {
        db::metrics::record_p089_deadline_exceeded("enumeration", mode.as_str());
    } else if status == InventoryStatus::Cancelled.as_str() {
        let source = if crate::tools::scanner::is_global_shutdown_requested() {
            "daemon_shutdown"
        } else {
            "transport_close"
        };
        db::metrics::record_p089_cancel(source, status);
    }
    db::metrics::record_p089_mutation_guard(
        dto.get("mutation_guard")
            .and_then(|g| g.get("status"))
            .and_then(serde_json::Value::as_str)
            .unwrap_or("unknown"),
    );
    db::metrics::record_p089_metric_health("pass");
}

/// Fail-closed check that every row's redaction/hash fields and every error's
/// message are safe before leaving this process boundary.
pub(crate) fn dto_redaction_is_safe(dto: &serde_json::Value) -> bool {
    let Some(rows) = dto.get("rows").and_then(serde_json::Value::as_array) else {
        return false;
    };
    let Some(errors) = dto.get("errors").and_then(serde_json::Value::as_array) else {
        return false;
    };
    rows.iter().all(is_row_redaction_safe)
        && errors
            .iter()
            .all(|e| e.get("message").and_then(serde_json::Value::as_str) == Some("<redacted>"))
}

fn is_lowercase_hex_len(s: &str, min_len: usize, max_len: usize) -> bool {
    (min_len..=max_len).contains(&s.len())
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn is_row_redaction_safe(row: &serde_json::Value) -> bool {
    let field = |k: &str| row.get(k).and_then(serde_json::Value::as_str);
    let (Some(display), Some(hash), Some(short), Some(corr)) = (
        field("path_display"),
        field("path_hash"),
        field("path_hash_short"),
        field("correlation_key"),
    ) else {
        return false;
    };
    let valid_display = display
        .strip_prefix("<redacted:")
        .and_then(|rest| rest.strip_suffix('>'))
        .is_some_and(|h| is_lowercase_hex_len(h, PATH_HASH_SHORT_MIN_LEN, PATH_HASH_SHORT_MAX_LEN));
    valid_display
        && is_lowercase_hex_len(hash, PATH_HASH_HEX_LEN, PATH_HASH_HEX_LEN)
        && is_lowercase_hex_len(short, PATH_HASH_SHORT_MIN_LEN, PATH_HASH_SHORT_MAX_LEN)
        && hash.starts_with(short)
        && corr == hash
}

pub(crate) fn redaction_failure_error_payload(dto: &serde_json::Value) -> serde_json::Value {
    let include_dry_run = dto.get("dry_run").is_some_and(|v| !v.is_null());
    error_payload(InventoryErrorCode::InternalError, include_dry_run)
}

/// Records `lane`'s parity verdict from the actual `dto` content and substitutes
/// a safe `internal_error` payload on failure (fail-closed across all 4 lanes).
pub(crate) fn record_and_enforce_lane_parity(
    lane: &str,
    dto: &serde_json::Value,
) -> serde_json::Value {
    let safe = dto_redaction_is_safe(dto);
    db::metrics::record_p089_readback_parity(lane, if safe { "pass" } else { "fail" });
    if safe {
        dto.clone()
    } else {
        db::metrics::record_p089_redaction_failure(lane);
        redaction_failure_error_payload(dto)
    }
}

fn resolve_meta_root() -> Option<PathBuf> {
    if let Ok(val) = std::env::var("CHAINWORKS_META_ROOT") {
        let p = Path::new(&val);
        if p.is_absolute() {
            return Some(p.to_path_buf());
        }
    }
    if let Some(root) = derive_meta_root_from_database_url() {
        return Some(root);
    }
    let home = std::env::var("HOME").ok()?;
    let p = PathBuf::from(home).join(".chainworks");
    p.is_dir().then_some(p)
}

fn derive_meta_root_from_database_url() -> Option<PathBuf> {
    let db_url = std::env::var("DATABASE_URL").ok()?;
    let path_str = db_url.strip_prefix("sqlite://")?.split('?').next()?;
    let p = Path::new(path_str);
    p.is_absolute()
        .then(|| p.parent().map(Path::to_path_buf))
        .flatten()
}

#[cfg(test)]
pub(crate) fn temp_artifact_inventory_env_test_lock() -> std::sync::MutexGuard<'static, ()> {
    use std::sync::{Mutex, OnceLock};
    static ENV_MUTEX: OnceLock<Mutex<()>> = OnceLock::new();
    ENV_MUTEX
        .get_or_init(|| Mutex::new(()))
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;
    use domain::temp_artifact_inventory::TEMP_ARTIFACT_INVENTORY_SCHEMA_VERSION;

    const TEST_RUN_ID: &str = "2c74aef7-739c-4ac6-baa0-f67ca36cc7ef";
    const OTHER_RUN_ID: &str = "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa";
    const MISSING_RUN_ID: &str = "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb";

    fn operator_principal() -> auth::Principal {
        auth::Principal::new("test-operator", domain::PrincipalClass::Operator)
    }

    fn automation_principal() -> auth::Principal {
        let mut p = auth::Principal::new("test-automation", domain::PrincipalClass::Operator);
        p.caller_class_override = Some(auth::CallerClass::Automation);
        p
    }

    struct ScopedEnv {
        _lock: std::sync::MutexGuard<'static, ()>,
        keys: Vec<&'static str>,
        _temps: Vec<tempfile::TempDir>,
    }

    impl ScopedEnv {
        fn new() -> Self {
            Self {
                _lock: temp_artifact_inventory_env_test_lock(),
                keys: Vec::new(),
                _temps: Vec::new(),
            }
        }

        fn disabled() -> Self {
            let mut env = Self::new();
            env.clear("CHAINWORKS_TEMP_ARTIFACT_INVENTORY_MODE");
            env
        }

        fn hidden_readback() -> Self {
            let mut env = Self::new();
            env.set("CHAINWORKS_TEMP_ARTIFACT_INVENTORY_MODE", "hidden_readback");
            env
        }

        fn hidden_readback_meta(meta_root: &Path, isolate_managed: bool) -> Self {
            let mut env = Self::hidden_readback();
            if isolate_managed {
                env.isolate_managed_roots();
            }
            env.set("CHAINWORKS_META_ROOT", meta_root);
            env
        }

        fn set(&mut self, key: &'static str, val: impl AsRef<std::ffi::OsStr>) -> &mut Self {
            std::env::set_var(key, val);
            self.keys.push(key);
            self
        }

        fn clear(&mut self, key: &'static str) -> &mut Self {
            std::env::remove_var(key);
            self.keys.push(key);
            self
        }

        fn isolate_managed_roots(&mut self) -> &mut Self {
            for key in [
                "CHAINWORKS_TEMP_ARTIFACT_CONTROL_PLANE_CACHE_ROOT",
                "CHAINWORKS_TEMP_ARTIFACT_PROVIDER_HOME_FALLBACK_ROOT",
                "CHAINWORKS_TEMP_ARTIFACT_LEGACY_TMP_ROOT",
            ] {
                let dir = tempfile::TempDir::new().expect("isolated root");
                std::env::set_var(key, dir.path());
                self.keys.push(key);
                self._temps.push(dir);
            }
            self
        }
    }

    impl Drop for ScopedEnv {
        fn drop(&mut self) {
            for key in &self.keys {
                std::env::remove_var(key);
            }
        }
    }

    async fn run_preview(
        params: serde_json::Value,
        principal: &auth::Principal,
    ) -> serde_json::Value {
        execute_inventory_preview(params, principal)
            .await
            .expect("preview must not return Err")
    }

    async fn preview_disabled(params: serde_json::Value) -> serde_json::Value {
        let _env = ScopedEnv::disabled();
        run_preview(params, &operator_principal()).await
    }

    fn safe_test_dto() -> serde_json::Value {
        let h = "ab".repeat(32);
        json!({
            "status": "complete",
            "dry_run": serde_json::Value::Null,
            "errors": [],
            "rows": [{
                "path_display": "<redacted:abababababab>",
                "path_hash": h,
                "path_hash_short": "abababababab",
                "correlation_key": h
            }]
        })
    }

    fn unsafe_test_dto() -> serde_json::Value {
        json!({
            "status": "complete",
            "dry_run": {"schema_version": "temp_artifact_dry_run_v1"},
            "rows": [{"path_display": "/Users/someone/not-redacted/path"}]
        })
    }

    fn assert_guard_flags(dto: &serde_json::Value, expected: bool) {
        let g = &dto["mutation_guard"];
        for flag in [
            "no_delete",
            "no_prune",
            "no_chmod",
            "no_persist",
            "no_retry",
        ] {
            assert_eq!(g[flag], expected, "mutation_guard.{flag}");
        }
    }

    // ── tool_specs tests ──────────────────────────────────────────────────────

    #[test]
    fn p089_temp_artifacts_tool_spec_has_correct_name() {
        let specs = tool_specs();
        assert_eq!(specs.len(), 1);
        assert_eq!(specs[0].name, "temp_artifacts.inventory.preview");
    }

    #[test]
    fn p089_temp_artifacts_tool_spec_input_schema_is_object() {
        assert_eq!(tool_specs()[0].input_schema["type"], "object");
    }

    #[test]
    fn p089_temp_artifacts_tool_spec_input_schema_requires_exactly_one_selector() {
        let specs = tool_specs();
        let one_of = specs[0].input_schema["oneOf"]
            .as_array()
            .expect("oneOf array");
        assert_eq!(one_of.len(), 2);
        assert!(one_of.iter().any(|b| b["required"] == json!(["run_id"])));
        assert!(one_of
            .iter()
            .any(|b| b["required"] == json!(["workspace_context"])));
    }

    #[test]
    fn p089_temp_artifacts_tool_spec_declares_output_schema() {
        let specs = tool_specs();
        let output_schema = specs[0].output_schema.as_ref().expect("output_schema");
        let required: Vec<&str> = output_schema["required"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|v| v.as_str())
            .collect();
        for field in [
            "schema_version",
            "status",
            "enabled_state",
            "generated_at",
            "limits_applied",
            "summary",
            "rows",
            "errors",
            "mutation_guard",
        ] {
            assert!(required.contains(&field), "missing {field}");
        }
    }

    // ── Disabled mode & mode env var tests ────────────────────────────────────

    #[tokio::test]
    async fn p089_disabled_mode_payload_has_correct_status() {
        let r = preview_disabled(json!({})).await;
        assert_eq!(r["status"], "disabled");
        assert_eq!(r["enabled_state"], "disabled");
        assert_eq!(r["schema_version"], TEMP_ARTIFACT_INVENTORY_SCHEMA_VERSION);
    }

    #[tokio::test]
    async fn p089_disabled_mode_payload_rows_is_empty() {
        let r = preview_disabled(json!({})).await;
        assert!(r["rows"].as_array().unwrap().is_empty());
        assert!(r["errors"].as_array().unwrap().is_empty());
    }

    #[tokio::test]
    async fn p089_disabled_mode_mutation_guard_no_delete() {
        assert_guard_flags(&preview_disabled(json!({})).await, true);
    }

    #[tokio::test]
    async fn p089_include_dry_run_false_makes_dry_run_null() {
        assert!(preview_disabled(json!({"include_dry_run": false})).await["dry_run"].is_null());
    }

    #[tokio::test]
    async fn p089_include_dry_run_true_includes_dry_run() {
        let r = preview_disabled(json!({"include_dry_run": true})).await;
        assert_eq!(r["dry_run"]["schema_version"], "temp_artifact_dry_run_v1");
    }

    #[test]
    fn p089_current_inventory_mode_defaults_to_disabled() {
        let _env = ScopedEnv::disabled();
        assert_eq!(current_inventory_mode(), InventoryMode::Disabled);
    }

    #[test]
    fn p089_current_inventory_mode_reads_env_var() {
        let _env = ScopedEnv::hidden_readback();
        assert_eq!(current_inventory_mode(), InventoryMode::HiddenReadback);
    }

    #[test]
    fn p089_current_inventory_mode_unknown_value_defaults_to_disabled() {
        let mut env = ScopedEnv::new();
        env.set("CHAINWORKS_TEMP_ARTIFACT_INVENTORY_MODE", "bogus_value");
        assert_eq!(current_inventory_mode(), InventoryMode::Disabled);
    }

    #[tokio::test]
    async fn p089_disabled_payload_limits_applied_has_required_fields() {
        let r = preview_disabled(json!({})).await;
        for f in ["limit", "timeout_ms", "queue_wait_ms"] {
            assert!(r["limits_applied"].get(f).is_some(), "limits_applied.{f}");
        }
    }

    #[tokio::test]
    async fn p089_disabled_payload_schema_version_matches_constant() {
        let r = preview_disabled(json!({})).await;
        assert_eq!(r["schema_version"], TEMP_ARTIFACT_INVENTORY_SCHEMA_VERSION);
    }

    #[tokio::test]
    async fn p089_invalid_limit_above_max_returns_error_status() {
        let r = preview_disabled(json!({"limit": 501})).await;
        assert_eq!(r["status"], "error");
        assert_eq!(r["errors"][0]["code"], "unknown");
        assert!(r["errors"][0]["phase"].is_null());
    }

    #[tokio::test]
    async fn p089_invalid_limit_negative_returns_error_status() {
        let r = preview_disabled(json!({"limit": -1})).await;
        assert_eq!(r["status"], "error");
        assert_eq!(r["errors"][0]["code"], "unknown");
    }

    #[tokio::test]
    async fn p089_invalid_timeout_ms_zero_returns_error_status() {
        let r = preview_disabled(json!({"timeout_ms": 0})).await;
        assert_eq!(r["status"], "error");
        assert_eq!(r["errors"][0]["code"], "unknown");
    }

    #[tokio::test]
    async fn p089_invalid_timeout_ms_above_max_returns_error_status() {
        let r = preview_disabled(json!({"timeout_ms": 5001})).await;
        assert_eq!(r["status"], "error");
        assert_eq!(r["errors"][0]["code"], "unknown");
    }

    #[tokio::test]
    async fn p089_disabled_mode_with_relative_override_returns_disabled_not_error() {
        let _env = ScopedEnv::disabled();
        let r = run_preview(
            json!({"test_root_override": "relative/path"}),
            &automation_principal(),
        )
        .await;
        assert_eq!(r["status"], "disabled");
        assert_eq!(r["enabled_state"], "disabled");
    }

    #[tokio::test]
    async fn p089_disabled_mode_with_traversal_override_returns_disabled_not_error() {
        let _env = ScopedEnv::disabled();
        let r = run_preview(
            json!({"test_root_override": "/tmp/foo/../etc"}),
            &automation_principal(),
        )
        .await;
        assert_eq!(r["status"], "disabled");
        assert_eq!(r["enabled_state"], "disabled");
    }

    #[tokio::test]
    async fn p089_disabled_mode_with_absolute_override_returns_disabled_without_fs_access() {
        let _env = ScopedEnv::disabled();
        let r = run_preview(
            json!({"test_root_override": "/tmp/chainworks-test-disabled"}),
            &automation_principal(),
        )
        .await;
        assert_eq!(r["status"], "disabled");
        assert_eq!(r["enabled_state"], "disabled");
    }

    #[tokio::test]
    async fn p089_disabled_mode_with_allowlisted_override_returns_disabled() {
        let dir = tempfile::TempDir::new().unwrap();
        let mut env = ScopedEnv::disabled();
        env.set("CHAINWORKS_TEMP_ARTIFACT_DIAGNOSTIC_TEST_ROOTS", dir.path());
        let r = run_preview(
            json!({"test_root_override": dir.path().to_str().unwrap()}),
            &automation_principal(),
        )
        .await;
        assert_eq!(r["status"], "disabled");
    }

    #[tokio::test]
    async fn p089_disabled_mode_with_outside_allowlist_override_returns_disabled() {
        let allowlist_dir = tempfile::TempDir::new().unwrap();
        let outside_dir = tempfile::TempDir::new().unwrap();
        let mut env = ScopedEnv::disabled();
        env.set(
            "CHAINWORKS_TEMP_ARTIFACT_DIAGNOSTIC_TEST_ROOTS",
            allowlist_dir.path(),
        );
        let r = run_preview(
            json!({"test_root_override": outside_dir.path().to_str().unwrap()}),
            &automation_principal(),
        )
        .await;
        assert_eq!(r["status"], "disabled");
    }

    #[tokio::test]
    async fn p089_valid_inputs_still_return_disabled_payload() {
        let r =
            preview_disabled(json!({"limit": 500, "timeout_ms": 5000, "include_dry_run": true}))
                .await;
        assert_eq!(r["status"], "disabled");
    }

    #[tokio::test]
    async fn p089_error_payload_mutation_guard_never_attests_pass() {
        let r = preview_disabled(json!({"limit": 999})).await;
        assert_eq!(r["status"], "error");
        assert_eq!(r["mutation_guard"]["status"], "skipped");
        assert_guard_flags(&r, false);
    }

    // ── Redaction & lane parity tests ─────────────────────────────────────────

    #[test]
    fn p089_enforce_lane_parity_and_redaction_fails_closed_on_unsafe_path_display() {
        let result = record_and_enforce_lane_parity("mcp", &unsafe_test_dto());
        assert_eq!(result["status"], "error");
        assert_eq!(result["errors"][0]["code"], "internal_error");
        assert_eq!(result["rows"].as_array().map(Vec::len), Some(0));
        assert!(!result["dry_run"].is_null());
    }

    #[test]
    fn p089_enforce_lane_parity_and_redaction_passes_through_safe_dto() {
        let safe_dto = safe_test_dto();
        assert_eq!(
            record_and_enforce_lane_parity("graphql", &safe_dto),
            safe_dto
        );
    }

    #[test]
    fn p089_dto_redaction_is_safe_rejects_missing_or_non_array_rows() {
        assert!(!dto_redaction_is_safe(&json!({"status": "complete"})));
        assert!(!dto_redaction_is_safe(
            &json!({"status": "complete", "rows": "not-an-array"})
        ));
        assert!(!dto_redaction_is_safe(
            &json!({"status": "complete", "rows": null})
        ));
    }

    #[test]
    fn p089_dto_redaction_is_safe_rejects_trailing_raw_path_after_valid_prefix() {
        assert!(!dto_redaction_is_safe(&json!({
            "status": "complete",
            "rows": [{"path_display": "<redacted:abc123abc123> /Users/user/secret/path"}]
        })));
    }

    #[test]
    fn p089_dto_redaction_is_safe_rejects_short_and_non_hex_hashes() {
        assert!(!dto_redaction_is_safe(&json!({
            "status": "complete",
            "rows": [{"path_display": "<redacted:abc>"}]
        })));
        assert!(!dto_redaction_is_safe(&json!({
            "status": "complete",
            "rows": [{"path_display": "<redacted:not-hex-chars>"}]
        })));
    }

    #[test]
    fn p089_dto_redaction_is_safe_rejects_malformed_full_path_hash() {
        assert!(!dto_redaction_is_safe(&json!({
            "status": "complete", "errors": [],
            "rows": [{
                "path_display": "<redacted:abababababab>",
                "path_hash": "not-a-real-hash",
                "path_hash_short": "abababababab",
                "correlation_key": "not-a-real-hash"
            }]
        })));
        assert!(!dto_redaction_is_safe(&json!({
            "status": "complete", "errors": [],
            "rows": [{"path_display": "<redacted:abababababab>"}]
        })));
    }

    #[test]
    fn p089_dto_redaction_is_safe_rejects_correlation_key_diverging_from_path_hash() {
        assert!(!dto_redaction_is_safe(&json!({
            "status": "complete", "errors": [],
            "rows": [{
                "path_display": "<redacted:abababababab>",
                "path_hash": "ab".repeat(32),
                "path_hash_short": "abababababab",
                "correlation_key": "/Users/someone/leaked/path"
            }]
        })));
    }

    #[test]
    fn p089_dto_redaction_is_safe_rejects_unredacted_error_message() {
        assert!(!dto_redaction_is_safe(&json!({
            "status": "error",
            "errors": [{"code": "internal_error", "message": "/Users/someone/real/path failed"}],
            "rows": []
        })));
    }

    #[test]
    fn p089_dto_redaction_is_safe_accepts_valid_hash_lengths() {
        let full_hash = "a".repeat(64);
        for len in [12usize, 14, 16, 18, 20] {
            let short_hash = "a".repeat(len);
            assert!(dto_redaction_is_safe(&json!({
                "status": "complete", "errors": [],
                "rows": [{
                    "path_display": format!("<redacted:{short_hash}>"),
                    "path_hash": full_hash,
                    "path_hash_short": short_hash,
                    "correlation_key": full_hash
                }]
            })));
        }
    }

    #[test]
    fn p089_record_and_enforce_lane_parity_fails_closed_for_reused_unsafe_dto() {
        let result = record_and_enforce_lane_parity("run_report", &unsafe_test_dto());
        assert_eq!(result["status"], "error");
        assert_eq!(result["errors"][0]["code"], "internal_error");
        assert_eq!(result["rows"].as_array().map(Vec::len), Some(0));
    }

    #[test]
    fn p089_record_and_enforce_lane_parity_passes_through_safe_reused_dto() {
        let safe_dto = safe_test_dto();
        assert_eq!(
            record_and_enforce_lane_parity("release_receipt", &safe_dto),
            safe_dto
        );
    }

    #[test]
    fn p089_timeout_payload_has_deadline_exceeded_status_and_error_code() {
        let dto = timeout_payload(true);
        assert_eq!(dto["status"], InventoryStatus::Timeout.as_str());
        assert_eq!(dto["rows"].as_array().map(Vec::len), Some(0));
        assert_eq!(
            dto["errors"][0]["code"],
            InventoryErrorCode::DeadlineExceeded.as_str()
        );
    }

    #[tokio::test]
    async fn p089_resolve_scope_and_override_rejects_relative_workspace_root_before_spawn_blocking()
    {
        let _env = ScopedEnv::hidden_readback();
        let r = run_preview(
            json!({"workspace_context": {"workspace_root": "relative/not/absolute"}}),
            &operator_principal(),
        )
        .await;
        assert_eq!(r["status"], "error");
    }

    #[tokio::test]
    async fn p089_disabled_payload_summary_has_all_required_metrics() {
        let r = preview_disabled(json!({})).await;
        for field in [
            "artifact_tree_count",
            "estimated_bytes",
            "active_or_recent_count",
            "terminal_candidate_count",
            "orphan_candidate_count",
            "legacy_unmanaged_count",
            "scan_error_count",
            "dry_run_candidate_count",
            "truncated",
            "queue_wait_ms",
        ] {
            assert!(r["summary"].get(field).is_some(), "summary.{field}");
        }
        assert_eq!(r["summary"]["estimated_bytes"], "0");
    }

    // ── Enabled scan & containment tests ──────────────────────────────────────

    #[tokio::test]
    async fn p089_hidden_readback_without_test_root_returns_complete_enabled() {
        let empty_meta = tempfile::TempDir::new().unwrap();
        let _env = ScopedEnv::hidden_readback_meta(empty_meta.path(), true);
        let r = run_preview(json!({"run_id": TEST_RUN_ID}), &operator_principal()).await;
        assert_eq!(r["status"], "complete");
        assert_eq!(r["enabled_state"], "enabled");
        assert_eq!(r["schema_version"], TEMP_ARTIFACT_INVENTORY_SCHEMA_VERSION);
        assert!(r["rows"].as_array().unwrap().is_empty());
    }

    #[tokio::test]
    async fn p089_hidden_readback_without_test_root_scans_requested_run_dir() {
        let meta_root = tempfile::TempDir::new().unwrap();
        let run_dir = meta_root.path().join("runs").join(TEST_RUN_ID);
        std::fs::create_dir_all(&run_dir).unwrap();
        std::fs::write(run_dir.join("artifact1"), b"data").unwrap();

        let _env = ScopedEnv::hidden_readback_meta(meta_root.path(), true);
        let r = run_preview(json!({"run_id": TEST_RUN_ID}), &operator_principal()).await;
        assert_eq!(r["status"], "complete");
        assert_eq!(r["enabled_state"], "enabled");
        let rows = r["rows"].as_array().unwrap();
        assert_eq!(rows.len(), 1);
        assert!(rows[0]["path_display"]
            .as_str()
            .unwrap()
            .starts_with("<redacted:"));
    }

    #[tokio::test]
    async fn p089_hidden_readback_with_test_root_override_scans_real_dir() {
        let dir = tempfile::TempDir::new().unwrap();
        std::fs::write(dir.path().join("artifact.txt"), b"test content").unwrap();
        let dir_path = dir.path().to_str().unwrap();

        let mut env = ScopedEnv::hidden_readback();
        env.set("CHAINWORKS_TEMP_ARTIFACT_DIAGNOSTIC_TEST_ROOTS", dir_path);
        let r = run_preview(
            json!({"run_id": TEST_RUN_ID, "test_root_override": dir_path}),
            &automation_principal(),
        )
        .await;
        assert_eq!(r["status"], "complete");
        assert_eq!(r["enabled_state"], "enabled");
        let rows = r["rows"].as_array().unwrap();
        assert_eq!(rows.len(), 1);
        assert!(rows[0]["path_display"]
            .as_str()
            .unwrap()
            .starts_with("<redacted:"));
        assert_eq!(rows[0]["path_hash"].as_str().unwrap().len(), 64);
        assert_eq!(rows[0]["correlation_key"], rows[0]["path_hash"]);
        assert_eq!(r["mutation_guard"]["no_delete"], true);
        assert_eq!(r["mutation_guard"]["no_persist"], true);
    }

    #[tokio::test]
    async fn p089_test_root_override_outside_allowlist_returns_error() {
        let dir = tempfile::TempDir::new().unwrap();
        let other_dir = tempfile::TempDir::new().unwrap();
        let mut env = ScopedEnv::hidden_readback();
        env.set("CHAINWORKS_TEMP_ARTIFACT_DIAGNOSTIC_TEST_ROOTS", dir.path());
        let r = run_preview(
            json!({"run_id": TEST_RUN_ID, "test_root_override": other_dir.path().to_str().unwrap()}),
            &automation_principal(),
        )
        .await;
        assert_eq!(r["status"], "error");
        assert_eq!(r["errors"][0]["code"], "invalid_root_override");
    }

    #[test]
    fn p089_resolve_contained_test_root_rejects_cross_allowlist_symlink_escape() {
        let root_a = tempfile::TempDir::new().unwrap();
        let root_b = tempfile::TempDir::new().unwrap();
        let target_in_b = root_b.path().join("target");
        std::fs::create_dir(&target_in_b).unwrap();
        let link_in_a = root_a.path().join("escape-link");
        std::os::unix::fs::symlink(&target_in_b, &link_in_a).unwrap();

        let mut env = ScopedEnv::new();
        env.set(
            "CHAINWORKS_TEMP_ARTIFACT_DIAGNOSTIC_TEST_ROOTS",
            format!("{}:{}", root_a.path().display(), root_b.path().display()),
        );
        assert!(resolve_contained_test_root(link_in_a.to_str().unwrap()).is_none());
    }

    #[test]
    fn p089_resolve_contained_test_root_accepts_same_root_symlink() {
        let root_a = tempfile::TempDir::new().unwrap();
        let target_in_a = root_a.path().join("target");
        std::fs::create_dir(&target_in_a).unwrap();
        let link_in_a = root_a.path().join("link");
        std::os::unix::fs::symlink(&target_in_a, &link_in_a).unwrap();

        let mut env = ScopedEnv::new();
        env.set(
            "CHAINWORKS_TEMP_ARTIFACT_DIAGNOSTIC_TEST_ROOTS",
            root_a.path(),
        );
        assert!(resolve_contained_test_root(link_in_a.to_str().unwrap()).is_some());
    }

    #[tokio::test]
    async fn p089_test_root_override_rejected_when_no_allowlist_configured() {
        let dir = tempfile::TempDir::new().unwrap();
        let mut env = ScopedEnv::hidden_readback();
        env.clear("CHAINWORKS_TEMP_ARTIFACT_DIAGNOSTIC_TEST_ROOTS");
        let r = run_preview(
            json!({"run_id": TEST_RUN_ID, "test_root_override": dir.path().to_str().unwrap()}),
            &automation_principal(),
        )
        .await;
        assert_eq!(r["status"], "error");
        assert_eq!(r["errors"][0]["code"], "invalid_root_override");
    }

    #[tokio::test]
    async fn p089_test_root_override_rejected_for_non_automation_caller() {
        let dir = tempfile::TempDir::new().unwrap();
        let mut env = ScopedEnv::hidden_readback();
        env.set("CHAINWORKS_TEMP_ARTIFACT_DIAGNOSTIC_TEST_ROOTS", dir.path());
        let r = run_preview(
            json!({"run_id": TEST_RUN_ID, "test_root_override": dir.path().to_str().unwrap()}),
            &operator_principal(),
        )
        .await;
        assert_eq!(r["status"], "error");
        assert_eq!(r["errors"][0]["code"], "invalid_root_override");
    }

    // ── Scope enforcement & strict parsing tests ──────────────────────────────

    #[tokio::test]
    async fn p089_hidden_readback_missing_scope_returns_error() {
        let meta = tempfile::TempDir::new().unwrap();
        let _env = ScopedEnv::hidden_readback_meta(meta.path(), false);
        assert_eq!(
            run_preview(json!({}), &operator_principal()).await["status"],
            "error"
        );
    }

    #[tokio::test]
    async fn p089_hidden_readback_both_selectors_returns_error() {
        let meta = tempfile::TempDir::new().unwrap();
        let _env = ScopedEnv::hidden_readback_meta(meta.path(), false);
        let r = run_preview(
            json!({"run_id": TEST_RUN_ID, "workspace_context": {}}),
            &operator_principal(),
        )
        .await;
        assert_eq!(r["status"], "error");
    }

    #[tokio::test]
    async fn p089_hidden_readback_run_id_scopes_scan_to_run_dir_only() {
        let meta = tempfile::TempDir::new().unwrap();
        let run_dir = meta.path().join("runs").join(TEST_RUN_ID);
        let other_dir = meta.path().join("runs").join(OTHER_RUN_ID);
        std::fs::create_dir_all(&run_dir).unwrap();
        std::fs::create_dir_all(&other_dir).unwrap();
        std::fs::write(run_dir.join("artifact.bin"), b"data").unwrap();
        std::fs::write(other_dir.join("other.bin"), b"other").unwrap();

        let _env = ScopedEnv::hidden_readback_meta(meta.path(), true);
        let r = run_preview(json!({"run_id": TEST_RUN_ID}), &operator_principal()).await;
        assert_eq!(r["status"], "complete");
        assert_eq!(r["enabled_state"], "enabled");
        assert_eq!(r["rows"].as_array().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn p089_hidden_readback_run_id_symlink_escape_returns_empty() {
        let meta = tempfile::TempDir::new().unwrap();
        let outside = tempfile::TempDir::new().unwrap();
        std::fs::write(outside.path().join("outside.bin"), b"outside").unwrap();
        let runs_dir = meta.path().join("runs");
        std::fs::create_dir_all(&runs_dir).unwrap();
        std::os::unix::fs::symlink(outside.path(), runs_dir.join(TEST_RUN_ID)).unwrap();

        let _env = ScopedEnv::hidden_readback_meta(meta.path(), true);
        let r = run_preview(json!({"run_id": TEST_RUN_ID}), &operator_principal()).await;
        assert_eq!(r["status"], "complete");
        assert!(r["rows"].as_array().unwrap().is_empty());
    }

    #[tokio::test]
    async fn p089_hidden_readback_run_id_nonexistent_run_returns_complete_empty() {
        let meta = tempfile::TempDir::new().unwrap();
        let _env = ScopedEnv::hidden_readback_meta(meta.path(), true);
        let r = run_preview(json!({"run_id": MISSING_RUN_ID}), &operator_principal()).await;
        assert_eq!(r["status"], "complete");
        assert!(r["rows"].as_array().unwrap().is_empty());
    }

    #[tokio::test]
    async fn p089_wrong_type_for_include_dry_run_returns_error() {
        assert_eq!(
            preview_disabled(json!({"include_dry_run": "yes"})).await["status"],
            "error"
        );
    }

    #[tokio::test]
    async fn p089_wrong_type_for_limit_returns_error() {
        assert_eq!(
            preview_disabled(json!({"limit": "500"})).await["status"],
            "error"
        );
    }

    #[tokio::test]
    async fn p089_wrong_type_for_test_root_override_returns_error() {
        let _env = ScopedEnv::disabled();
        let r = run_preview(
            json!({"run_id": TEST_RUN_ID, "test_root_override": 42}),
            &automation_principal(),
        )
        .await;
        assert_eq!(r["status"], "error");
    }

    #[test]
    fn p089_derive_meta_root_from_database_url_parses_sqlite_prefix() {
        let mut env = ScopedEnv::new();
        env.set(
            "DATABASE_URL",
            "sqlite:///Users/user/Documents/Chainworks Forge/.chainworks/control-plane.db?mode=rwc",
        );
        assert_eq!(
            derive_meta_root_from_database_url(),
            Some(PathBuf::from(
                "/Users/user/Documents/Chainworks Forge/.chainworks"
            ))
        );
    }

    #[tokio::test]
    async fn p089_hidden_readback_test_root_override_invalid_returns_error() {
        let _env = ScopedEnv::hidden_readback();
        let r = run_preview(
            json!({"run_id": TEST_RUN_ID, "test_root_override": "relative/path"}),
            &automation_principal(),
        )
        .await;
        assert_eq!(r["status"], "error");
        assert_eq!(r["errors"][0]["code"], "invalid_root_override");
    }

    #[tokio::test]
    async fn p089_run_id_absolute_path_returns_error() {
        let meta = tempfile::TempDir::new().unwrap();
        let _env = ScopedEnv::hidden_readback_meta(meta.path(), false);
        assert_eq!(
            run_preview(json!({"run_id": "/etc"}), &operator_principal()).await["status"],
            "error"
        );
    }

    #[tokio::test]
    async fn p089_run_id_traversal_returns_error() {
        let meta = tempfile::TempDir::new().unwrap();
        let _env = ScopedEnv::hidden_readback_meta(meta.path(), false);
        assert_eq!(
            run_preview(json!({"run_id": "../../../etc"}), &operator_principal()).await["status"],
            "error"
        );
    }

    #[tokio::test]
    async fn p089_run_id_path_separator_returns_error() {
        let meta = tempfile::TempDir::new().unwrap();
        let _env = ScopedEnv::hidden_readback_meta(meta.path(), false);
        assert_eq!(
            run_preview(json!({"run_id": "foo/bar"}), &operator_principal()).await["status"],
            "error"
        );
    }

    // ── workspace_context & managed-root tests ────────────────────────────────

    #[tokio::test]
    async fn p089_workspace_context_scans_only_known_managed_descendants() {
        let workspace = tempfile::TempDir::new().unwrap();
        let run_root = workspace.path().join(".chainworks/runs").join(TEST_RUN_ID);
        std::fs::create_dir_all(&run_root).unwrap();
        std::fs::write(run_root.join("artifact.bin"), b"managed").unwrap();
        std::fs::write(
            workspace.path().join("unrelated-secret.txt"),
            b"do not scan",
        )
        .unwrap();

        let mut env = ScopedEnv::new();
        env.isolate_managed_roots()
            .set("CHAINWORKS_TEMP_ARTIFACT_INVENTORY_MODE", "hidden_readback");
        let r = run_preview(
            json!({"workspace_context": {"workspace_root": workspace.path().to_str().unwrap()}}),
            &operator_principal(),
        )
        .await;
        assert_eq!(r["status"], "complete");
        let rows = r["rows"].as_array().unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["root_kind"], "run_meta_root");
        assert!(rows.iter().all(|row| row["path_display"]
            .as_str()
            .is_some_and(|d| !d.contains("unrelated-secret"))));
    }

    #[tokio::test]
    async fn p089_workspace_context_requires_canonical_existing_directory() {
        let missing =
            std::env::temp_dir().join(format!("p089-missing-workspace-{}", uuid::Uuid::new_v4()));
        let mut env = ScopedEnv::new();
        env.set("CHAINWORKS_TEMP_ARTIFACT_INVENTORY_MODE", "hidden_readback");
        let r = run_preview(
            json!({"workspace_context": {"workspace_root": missing.to_str().unwrap()}}),
            &operator_principal(),
        )
        .await;
        assert_eq!(r["status"], "error");
    }

    #[tokio::test]
    async fn p089_resource_exhausted_preempts_scope_resolution_filesystem_work() {
        let workspace = tempfile::TempDir::new().unwrap();
        let run_root = workspace.path().join(".chainworks/runs").join(TEST_RUN_ID);
        std::fs::create_dir_all(&run_root).unwrap();
        std::fs::write(run_root.join("artifact.bin"), b"managed").unwrap();

        let mut env = ScopedEnv::new();
        env.set("CHAINWORKS_TEMP_ARTIFACT_INVENTORY_MODE", "hidden_readback");
        let raw_workspace_root = workspace.path().to_str().unwrap().to_string();
        let hash = domain::temp_artifact_inventory::compute_path_hash(
            raw_workspace_root.as_bytes(),
            RootKind::Unknown,
        );
        let context_key = format!("workspace:{}", &hash[..12]);
        let held: Vec<_> = (0..domain::temp_artifact_inventory::SCAN_CONTEXT_PERMIT_MAX)
            .map(|_| crate::tools::scanner::ScanPermitGuard::try_acquire(&context_key).unwrap())
            .collect();

        let r = run_preview(
            json!({"workspace_context": {"workspace_root": raw_workspace_root}}),
            &operator_principal(),
        )
        .await;
        drop(held);
        assert_eq!(r["status"], "resource_exhausted");
    }

    #[tokio::test]
    async fn p089_include_dry_run_false_rows_have_null_dry_run_recommendation() {
        let meta = tempfile::TempDir::new().unwrap();
        let run_dir = meta.path().join("runs").join(TEST_RUN_ID);
        std::fs::create_dir_all(&run_dir).unwrap();
        std::fs::write(run_dir.join("artifact1"), b"data").unwrap();

        let mut env = ScopedEnv::new();
        env.isolate_managed_roots()
            .set("CHAINWORKS_TEMP_ARTIFACT_INVENTORY_MODE", "hidden_readback")
            .set("CHAINWORKS_META_ROOT", meta.path());
        let r = run_preview(
            json!({"run_id": TEST_RUN_ID, "include_dry_run": false}),
            &operator_principal(),
        )
        .await;
        assert_eq!(r["status"], "complete");
        assert!(r["dry_run"].is_null());
        for row in r["rows"].as_array().unwrap() {
            assert!(row["dry_run_recommendation"].is_null());
        }
    }

    #[test]
    fn p089_workspace_common_roots_include_provider_home_cache_and_legacy_tmp() {
        let workspace = tempfile::TempDir::new().unwrap();
        for sub in [
            ".chainworks/cargo-target",
            ".forge-codex-acp",
            ".chainworks/tmp",
        ] {
            std::fs::create_dir_all(workspace.path().join(sub)).unwrap();
        }
        let kinds: Vec<_> =
            discover_workspace_common_roots(&std::fs::canonicalize(workspace.path()).unwrap())
                .into_iter()
                .map(|r| r.root_kind)
                .collect();
        assert_eq!(kinds.len(), 3);
        assert!(kinds.contains(&RootKind::ControlPlaneCache));
        assert!(kinds.contains(&RootKind::ProviderHomeCopy));
        assert!(kinds.contains(&RootKind::LegacyChainworksTmp));
    }

    #[tokio::test]
    async fn p089_managed_and_legacy_roots_are_scanned_by_default() {
        let meta = tempfile::TempDir::new().unwrap();
        let cache = tempfile::TempDir::new().unwrap();
        let provider = tempfile::TempDir::new().unwrap();
        let legacy = tempfile::TempDir::new().unwrap();
        std::fs::write(cache.path().join("cached.bin"), b"cache").unwrap();
        std::fs::write(provider.path().join("home.bin"), b"home").unwrap();
        std::fs::write(legacy.path().join("legacy.bin"), b"legacy").unwrap();

        let mut env = ScopedEnv::new();
        env.set("CHAINWORKS_TEMP_ARTIFACT_INVENTORY_MODE", "hidden_readback")
            .set("CHAINWORKS_META_ROOT", meta.path())
            .set(
                "CHAINWORKS_TEMP_ARTIFACT_CONTROL_PLANE_CACHE_ROOT",
                cache.path(),
            )
            .set(
                "CHAINWORKS_TEMP_ARTIFACT_PROVIDER_HOME_FALLBACK_ROOT",
                provider.path(),
            )
            .set("CHAINWORKS_TEMP_ARTIFACT_LEGACY_TMP_ROOT", legacy.path());
        let r = run_preview(json!({"run_id": TEST_RUN_ID}), &operator_principal()).await;
        assert_eq!(r["status"], "complete");
        assert!(r["limits_applied"]
            .get("global_roots_scan_enabled")
            .is_none());
        let rows = r["rows"].as_array().unwrap();
        assert_eq!(rows.len(), 3);
        let root_kinds: std::collections::BTreeSet<&str> = rows
            .iter()
            .filter_map(|row| row["root_kind"].as_str())
            .collect();
        assert!(root_kinds.contains("control_plane_cache"));
        assert!(root_kinds.contains("provider_home_copy"));
        assert!(root_kinds.contains("legacy_chainworks_tmp"));
    }

    // ── mcp-result-schema.fixture.json conformance ────────────────────────────

    fn matches_known_pattern(pattern: &str, value: &str) -> bool {
        match pattern {
            "^(0|[1-9][0-9]*)$" => {
                domain::temp_artifact_inventory::ByteCountString::new(value).is_ok()
            }
            "^[0-9a-f]{64}$" => is_lowercase_hex_len(value, 64, 64),
            "^[0-9a-f]{12,20}$" => is_lowercase_hex_len(value, 12, 20),
            other => panic!("unrecognized pattern {other:?}"),
        }
    }

    fn validate_json_schema(
        schema: &serde_json::Value,
        instance: &serde_json::Value,
        path: &str,
        errors: &mut Vec<String>,
    ) {
        if let Some(c) = schema.get("const").filter(|c| *c != instance) {
            errors.push(format!("{path}: expected const {c}, got {instance}"));
        }
        if let Some(arr) = schema.get("enum").and_then(|v| v.as_array()) {
            if !arr.contains(instance) {
                errors.push(format!("{path}: {instance} not in enum {arr:?}"));
            }
        }
        if let Some(ty) = schema.get("type") {
            let allowed: Vec<&str> = match ty {
                serde_json::Value::String(s) => vec![s.as_str()],
                serde_json::Value::Array(a) => a.iter().filter_map(|v| v.as_str()).collect(),
                _ => vec![],
            };
            let ok = allowed.iter().any(|t| match *t {
                "string" => instance.is_string(),
                "integer" => instance.is_i64() || instance.is_u64(),
                "number" => instance.is_number(),
                "boolean" => instance.is_boolean(),
                "object" => instance.is_object(),
                "array" => instance.is_array(),
                "null" => instance.is_null(),
                other => panic!("unrecognized JSON Schema type {other:?}"),
            });
            if !allowed.is_empty() && !ok {
                errors.push(format!("{path}: expected {allowed:?}, got {instance}"));
            }
        }
        if let (Some(pat), Some(s)) = (
            schema.get("pattern").and_then(|v| v.as_str()),
            instance.as_str(),
        ) {
            if !matches_known_pattern(pat, s) {
                errors.push(format!("{path}: {s:?} does not match {pat:?}"));
            }
        }
        if let Some(s) = instance.as_str() {
            if let Some(min) = schema.get("minLength").and_then(|v| v.as_u64()) {
                if (s.len() as u64) < min {
                    errors.push(format!("{path}: len < minLength {min}"));
                }
            }
            if let Some(max) = schema.get("maxLength").and_then(|v| v.as_u64()) {
                if (s.len() as u64) > max {
                    errors.push(format!("{path}: len > maxLength {max}"));
                }
            }
        }
        if let Some(obj) = instance.as_object() {
            if let Some(req) = schema.get("required").and_then(|v| v.as_array()) {
                for key in req.iter().filter_map(|v| v.as_str()) {
                    if !obj.contains_key(key) {
                        errors.push(format!("{path}: missing required {key:?}"));
                    }
                }
            }
            let props = schema.get("properties").and_then(|v| v.as_object());
            let allow_extra =
                schema.get("additionalProperties") != Some(&serde_json::Value::Bool(false));
            for (k, v) in obj {
                match props.and_then(|p| p.get(k)) {
                    Some(ps) => validate_json_schema(ps, v, &format!("{path}.{k}"), errors),
                    None if !allow_extra => {
                        errors.push(format!("{path}: unexpected property {k:?}"))
                    }
                    None => {}
                }
            }
        }
        if let (Some(items_schema), Some(arr)) = (schema.get("items"), instance.as_array()) {
            if let Some(max) = schema.get("maxItems").and_then(|v| v.as_u64()) {
                if (arr.len() as u64) > max {
                    errors.push(format!("{path}: array len > maxItems {max}"));
                }
            }
            for (i, item) in arr.iter().enumerate() {
                validate_json_schema(items_schema, item, &format!("{path}[{i}]"), errors);
            }
        }
    }

    fn assert_validates_against_mcp_result_schema(instance: &serde_json::Value) {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(
            "../../../docs/evidence/089/temp-inventory/contracts/mcp-result-schema.fixture.json",
        );
        let schema: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).expect("read fixture"))
                .expect("valid JSON");
        let mut errors = Vec::new();
        validate_json_schema(&schema, instance, "$", &mut errors);
        assert!(errors.is_empty(), "schema errors:\n{}", errors.join("\n"));
    }

    #[tokio::test]
    async fn p089_mcp_result_schema_fixture_validates_real_disabled_payload() {
        let mut env = ScopedEnv::new();
        env.set("CHAINWORKS_TEMP_ARTIFACT_INVENTORY_MODE", "disabled");
        let r = run_preview(json!({}), &operator_principal()).await;
        assert_eq!(r["status"], "disabled");
        assert_validates_against_mcp_result_schema(&r);
    }

    #[tokio::test]
    async fn p089_mcp_result_schema_fixture_validates_real_error_payload_with_populated_errors() {
        let mut env = ScopedEnv::new();
        env.clear("CHAINWORKS_TEMP_ARTIFACT_INVENTORY_MODE");
        let r = run_preview(json!({"limit": 501}), &operator_principal()).await;
        assert_eq!(r["status"], "error");
        assert!(!r["errors"].as_array().unwrap().is_empty());
        assert_validates_against_mcp_result_schema(&r);
    }

    #[tokio::test]
    async fn p089_mcp_result_schema_fixture_validates_real_scanned_payload_with_rows() {
        let dir = tempfile::TempDir::new().unwrap();
        std::fs::write(dir.path().join("artifact.txt"), b"test content").unwrap();
        let dir_path = dir.path().to_str().unwrap();

        let mut env = ScopedEnv::new();
        env.set("CHAINWORKS_TEMP_ARTIFACT_INVENTORY_MODE", "hidden_readback")
            .set("CHAINWORKS_TEMP_ARTIFACT_DIAGNOSTIC_TEST_ROOTS", dir_path);
        let r = run_preview(
            json!({"run_id": TEST_RUN_ID, "test_root_override": dir_path}),
            &automation_principal(),
        )
        .await;
        assert_eq!(r["status"], "complete");
        assert_eq!(r["rows"].as_array().unwrap().len(), 1);
        assert!(r["dry_run"].is_object());
        assert_validates_against_mcp_result_schema(&r);
    }
}
