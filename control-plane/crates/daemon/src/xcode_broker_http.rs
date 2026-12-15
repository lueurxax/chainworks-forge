use std::sync::Arc;

use acp::{
    xcode_headless_runtime::HeadlessRuntimeError, XcodeBrokerHealthState, XcodeMcpBridgePool,
};
use axum::{
    body::Bytes,
    extract::{DefaultBodyLimit, Path, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use domain::xcode_contract::{parse_unique_json, ContractError, MAX_SAFE_INTEGER};
use serde_json::{json, Map, Value};

/// Maximum request body size for the Xcode MCP broker endpoint (SEC-XCODE-001).
const XCODE_BROKER_BODY_LIMIT_BYTES: usize = 1024 * 1024;
const MAX_RPC_STRING_BYTES: usize = 256;
const ANTIGRAVITY_TOOL_CALL_METADATA: [(&str, usize); 3] = [
    ("antigravity.google/artifacts_dir", 4096),
    ("antigravity.google/conversation_id", MAX_RPC_STRING_BYTES),
    (
        "antigravity.google/root_conversation_id",
        MAX_RPC_STRING_BYTES,
    ),
];

pub fn routes(pool: Arc<XcodeMcpBridgePool>) -> Router {
    Router::new()
        .route("/xcode-mcp/health", get(handle_health))
        .route("/xcode-mcp/{lease_id}", post(handle_xcode_mcp_post))
        // SEC-XCODE-001: reject oversized bodies before authentication and body buffering.
        .layer(DefaultBodyLimit::max(XCODE_BROKER_BODY_LIMIT_BYTES))
        .with_state(pool)
}

async fn handle_health(State(pool): State<Arc<XcodeMcpBridgePool>>) -> impl IntoResponse {
    use XcodeBrokerHealthState as H;
    let health = pool.health_snapshot().await;
    let authority_message;
    let (reason, message) = match health.state {
        H::Disabled if pool.journal_authority_failure().is_some() => {
            authority_message = format!(
                "Xcode journal authority unavailable: {}",
                pool.journal_authority_failure().unwrap()
            );
            (
                "xcode_journal_authority_unavailable",
                authority_message.as_str(),
            )
        }
        H::Disabled => ("xcode_mcp_broker_disabled", "Xcode broker disabled"),
        H::Healthy => ("healthy", "Xcode broker healthy"),
        H::Failed => (
            "xcode_mcp_backend_unavailable",
            "Xcode broker failed: backend unavailable",
        ),
        H::Degraded => match health.reason_code.as_str() {
            "xcode_mcp_stale_leases" => (
                "xcode_mcp_stale_leases",
                "Xcode broker degraded: stale leases",
            ),
            "xcode_observation_persist_failed" => (
                "xcode_observation_persist_failed",
                "Xcode broker degraded: observation persistence failures",
            ),
            _ => (
                "xcode_mcp_capacity_backpressure",
                "Xcode broker degraded: capacity backpressure",
            ),
        },
    };
    let bounded = |count: usize| count.min(u32::MAX as usize);
    let timestamp = chrono::DateTime::parse_from_rfc3339(&health.last_transition_at)
        .map(|time| time.with_timezone(&chrono::Utc).to_rfc3339())
        .unwrap_or_default();
    Json(json!({
        "state": health.state,
        "reason_code": reason,
        "can_acquire_new_xcode_leases": health.can_acquire_new_xcode_leases,
        "active_lease_count": bounded(health.active_lease_count),
        "initialize_queue_depth": bounded(health.initialize_queue_depth),
        "last_transition_at": timestamp,
        "operator_message": message,
        "active_leases": bounded(health.active_leases),
        "queued_leases": bounded(health.queued_leases),
        "max_active_leases": bounded(health.max_active_leases),
        "max_queued_leases": bounded(health.max_queued_leases),
        "broker_disabled": health.broker_disabled,
        "backend_available": health.backend_available,
        "observation_persistence_failures": health.observation_persistence_failures.min(u32::MAX as u64),
        "stale_lease_count": bounded(health.stale_lease_count),
        "backend_session_count": bounded(health.backend_session_count),
        "helper_cleanup_reaped_leases_total": health.helper_cleanup_reaped_leases_total.min(u32::MAX as u64),
        "headless_runtime_schema_versions": [1]
    }))
}

async fn handle_xcode_mcp_post(
    State(pool): State<Arc<XcodeMcpBridgePool>>,
    Path(lease_id): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let _ = pool.cleanup_first_connect_timeouts().await;
    let _ = pool.cleanup_idle_active_leases().await;
    let authorization = headers
        .get("authorization")
        .and_then(|value| value.to_str().ok());
    if let Err(error) = pool
        .authorize_and_mark_lease_active(&lease_id, authorization)
        .await
    {
        let wire = if error.to_string().split(':').next() == Some("xcode_mcp_broker_disabled") {
            WireError::Disabled
        } else {
            WireError::Unauthorized
        };
        return wire.response(Value::Null);
    }

    let mut request_json = match parse_unique_json(&body) {
        Ok(json) => json,
        Err(ContractError::InputTooLarge) => return StatusCode::PAYLOAD_TOO_LARGE.into_response(),
        Err(ContractError::DuplicateKey | ContractError::UnsafeNumber) => {
            return WireError::InvalidRequest.response(Value::Null);
        }
        Err(_) => return WireError::Parse.response(Value::Null),
    };
    let id = request_json
        .get("id")
        .filter(|id| valid_rpc_id(id))
        .cloned()
        .unwrap_or(Value::Null);
    let is_notification = match validate_rpc_request(&request_json) {
        Ok(is_notification) => is_notification,
        Err(error) => return error.response(id),
    };
    if pool
        .authorize_json_rpc_request(&lease_id, &request_json)
        .await
        .is_err()
    {
        return WireError::Denied.response(id);
    }

    if request_json["method"] == "tools/call" {
        if let Some(meta) = request_json
            .pointer_mut("/params/_meta")
            .and_then(Value::as_object_mut)
        {
            for (key, _) in ANTIGRAVITY_TOOL_CALL_METADATA {
                meta.remove(key);
            }
        }
    }

    match pool.forward_json_rpc_request(&lease_id, request_json).await {
        Ok(_) if is_notification => StatusCode::ACCEPTED.into_response(),
        Ok(response) => {
            let Some(envelope) = closed_object(
                &response,
                &["jsonrpc", "id", "result", "error"],
                &["jsonrpc", "id"],
            ) else {
                return WireError::Contract.response(id);
            };
            if envelope.get("jsonrpc").and_then(Value::as_str) != Some("2.0")
                || envelope.get("id") != Some(&id)
                || envelope.contains_key("result") == envelope.contains_key("error")
            {
                return WireError::Contract.response(id);
            }
            if envelope.contains_key("error") {
                return WireError::Backend.response(id);
            }
            (StatusCode::OK, Json(response)).into_response()
        }
        Err(error) => {
            let wire = if let Some(runtime_err) = error.downcast_ref::<HeadlessRuntimeError>() {
                match runtime_err {
                    HeadlessRuntimeError::PermissionDenied => WireError::PermissionDenied,
                    HeadlessRuntimeError::InactiveInvocation => WireError::InactiveInvocation,
                    HeadlessRuntimeError::ProjectHeld => WireError::ProjectHeld,
                    HeadlessRuntimeError::OutcomeUnknown => WireError::OutcomeUnknown,
                    HeadlessRuntimeError::AlreadyRecorded => WireError::AlreadyRecorded,
                }
            } else {
                match error.downcast_ref::<ContractError>() {
                    Some(ContractError::InvalidArguments) => WireError::InvalidParams,
                    Some(_) => WireError::Contract,
                    None => WireError::Backend,
                }
            };
            wire.response(id)
        }
    }
}

fn bounded_string(value: &Value, max: usize) -> bool {
    value
        .as_str()
        .is_some_and(|s| !s.is_empty() && s.len() <= max)
}

fn valid_rpc_id(value: &Value) -> bool {
    bounded_string(value, MAX_RPC_STRING_BYTES)
        || value
            .as_i64()
            .is_some_and(|id| id.unsigned_abs() <= MAX_SAFE_INTEGER)
}

fn closed_object<'a>(
    value: &'a Value,
    allowed: &[&str],
    required: &[&str],
) -> Option<&'a Map<String, Value>> {
    let object = value.as_object()?;
    (object.keys().all(|k| allowed.contains(&k.as_str()))
        && required.iter().all(|k| object.contains_key(*k)))
    .then_some(object)
}

fn valid_request_meta(params: &Map<String, Value>, tool_call: bool) -> bool {
    params.get("_meta").is_none_or(|meta| {
        meta.as_object().is_some_and(|fields| {
            fields.iter().all(|(key, value)| {
                if key == "progressToken" {
                    return valid_rpc_id(value);
                }
                tool_call
                    && ANTIGRAVITY_TOOL_CALL_METADATA
                        .iter()
                        .any(|(allowed, limit)| key == allowed && bounded_string(value, *limit))
            })
        })
    })
}

fn validate_rpc_request(request: &Value) -> Result<bool, WireError> {
    let envelope = closed_object(
        request,
        &["jsonrpc", "id", "method", "params"],
        &["jsonrpc", "method"],
    )
    .ok_or(WireError::InvalidRequest)?;
    if envelope["jsonrpc"] != "2.0" || !bounded_string(&envelope["method"], 128) {
        return Err(WireError::InvalidRequest);
    }
    let method = envelope["method"]
        .as_str()
        .ok_or(WireError::InvalidRequest)?;
    let notification = matches!(
        method,
        "notifications/initialized" | "notifications/cancelled" | "notifications/progress"
    );
    if (notification && envelope.contains_key("id"))
        || (!notification && !envelope.get("id").is_some_and(valid_rpc_id))
    {
        return Err(WireError::InvalidRequest);
    }
    let params = envelope.get("params");
    let valid = match method {
        "ping" | "notifications/initialized" => {
            params.is_none_or(|p| closed_object(p, &[], &[]).is_some())
        }
        "tools/list" => params.is_none_or(|p| {
            closed_object(p, &["cursor", "_meta"], &[]).is_some_and(|p| {
                p.get("cursor")
                    .is_none_or(|v| bounded_string(v, MAX_RPC_STRING_BYTES))
                    && valid_request_meta(p, false)
            })
        }),
        "tools/call" => params.is_some_and(|p| {
            closed_object(p, &["name", "arguments", "_meta"], &["name", "arguments"]).is_some_and(
                |p| {
                    bounded_string(&p["name"], MAX_RPC_STRING_BYTES)
                        && p["arguments"].is_object()
                        && valid_request_meta(p, true)
                },
            )
        }),
        "initialize" => params.is_some_and(valid_initialize_params),
        "notifications/cancelled" => params.is_some_and(|p| {
            closed_object(p, &["requestId", "reason"], &["requestId"]).is_some_and(|p| {
                valid_rpc_id(&p["requestId"])
                    && p.get("reason").is_none_or(|v| bounded_string(v, 512))
            })
        }),
        "notifications/progress" => params.is_some_and(|p| {
            closed_object(
                p,
                &["progressToken", "progress", "total", "message"],
                &["progressToken", "progress"],
            )
            .is_some_and(|p| {
                let nonnegative = |v: &Value| v.as_f64().is_some_and(|n| n.is_finite() && n >= 0.0);
                valid_rpc_id(&p["progressToken"])
                    && nonnegative(&p["progress"])
                    && p.get("total").is_none_or(nonnegative)
                    && p.get("message").is_none_or(|v| bounded_string(v, 512))
            })
        }),
        _ => return Err(WireError::MethodNotFound),
    };
    if !valid {
        return Err(if notification {
            WireError::InvalidRequest
        } else {
            WireError::InvalidParams
        });
    }
    Ok(notification)
}

fn valid_initialize_params(params: &Value) -> bool {
    let Some(params) = closed_object(
        params,
        &["protocolVersion", "capabilities", "clientInfo"],
        &["protocolVersion", "capabilities", "clientInfo"],
    ) else {
        return false;
    };
    bounded_string(&params["protocolVersion"], 64)
        && closed_object(
            &params["clientInfo"],
            &["name", "version", "title"],
            &["name", "version"],
        )
        .is_some_and(|info| {
            info.values()
                .all(|v| bounded_string(v, MAX_RPC_STRING_BYTES))
        })
        && closed_object(
            &params["capabilities"],
            &["roots", "sampling", "elicitation"],
            &[],
        )
        .is_some_and(|caps| {
            caps.iter().all(|(name, value)| match name.as_str() {
                "roots" => closed_object(value, &["listChanged"], &[])
                    .is_some_and(|r| r.get("listChanged").is_none_or(Value::is_boolean)),
                "elicitation" => closed_object(value, &["form", "url"], &[]).is_some_and(|m| {
                    m.values()
                        .all(|mode| closed_object(mode, &[], &[]).is_some())
                }),
                _ => closed_object(value, &[], &[]).is_some(),
            })
        })
}

#[derive(Clone, Copy)]
enum WireError {
    Parse,
    InvalidRequest,
    MethodNotFound,
    InvalidParams,
    Unauthorized,
    Disabled,
    Denied,
    Backend,
    Contract,
    PermissionDenied,
    InactiveInvocation,
    ProjectHeld,
    OutcomeUnknown,
    AlreadyRecorded,
}

impl WireError {
    fn response(self, id: Value) -> Response {
        use StatusCode as S;
        use WireError as E;
        const BAD: S = S::BAD_REQUEST;
        const OK: S = S::OK;
        const UNAUTH: S = S::UNAUTHORIZED;
        const FORB: S = S::FORBIDDEN;
        const UNAVAIL: S = S::SERVICE_UNAVAILABLE;
        let retry = if matches!(self, E::Disabled) {
            "after_operator_action"
        } else {
            "never"
        };
        let binding_state = match self {
            E::PermissionDenied | E::ProjectHeld | E::OutcomeUnknown => "action_required",
            E::InactiveInvocation => "revoked",
            _ => "unknown",
        };
        let (status, code, reason, message) = match self {
            E::Parse => (BAD, -32700, "request_invalid", "Invalid JSON"),
            E::InvalidRequest => (BAD, -32600, "request_invalid", "Invalid JSON-RPC request"),
            E::MethodNotFound => (OK, -32601, "request_invalid", "Method not found"),
            E::InvalidParams => (OK, -32602, "request_invalid", "Invalid parameters"),
            E::Unauthorized => (UNAUTH, -32000, "unauthorized", "Unauthorized"),
            E::Disabled => (UNAVAIL, -32000, "broker_disabled", "Xcode broker disabled"),
            E::Denied => (FORB, -32004, "scope_denied", "Request denied"),
            E::Backend => (
                OK,
                -32003,
                "service_unavailable",
                "Xcode service unavailable",
            ),
            E::Contract => (
                OK,
                -32003,
                "contract_incompatible",
                "Xcode contract incompatible",
            ),
            E::PermissionDenied => (FORB, -32004, "permission_denied", "Xcode permission denied"),
            E::InactiveInvocation => (OK, -32003, "workspace_stale", "Xcode invocation inactive"),
            E::ProjectHeld => (OK, -32003, "outcome_unknown", "Xcode project held"),
            E::OutcomeUnknown => (
                OK,
                -32003,
                "outcome_unknown",
                "Xcode effect outcome unknown",
            ),
            E::AlreadyRecorded => (
                OK,
                -32003,
                "operation_conflict",
                "Xcode effect already recorded",
            ),
        };
        (
            status,
            Json(json!({
                "jsonrpc": "2.0", "id": id,
                "error": {"code": code, "message": message, "data": {
                    "schema_version": 1, "code": reason, "retry": retry,
                    "attempt_id": null, "binding_state": binding_state
                }}
            })),
        )
            .into_response()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use acp::{
        AcpMcpServerPayload, BrokeredXcodeMcpIntent, ExecutionRequest,
        NoopXcodeRuntimeObservationSink, ResolvedMcpServerTransport, XcodeBrokerHealthState,
        XcodeBrokerLeaseAttacher, XcodeMcpBackend, XcodeMcpBackendRequestContext,
        XcodeMcpBridgePoolConfig, XcodeMcpLeaseState,
    };
    use axum::body::{to_bytes, Body};
    use axum::http::Request;
    use domain::discovery::LegacyBroadDiscoveryPolicy;
    use domain::ids::RunId;
    use std::collections::{BTreeMap, BTreeSet};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;
    use tower::ServiceExt;

    struct WireBackend {
        calls: AtomicUsize,
        response: Option<Value>,
        last_metadata: std::sync::Mutex<Option<Value>>,
        last_lease_id: std::sync::Mutex<Option<String>>,
        methods: std::sync::Mutex<Vec<String>>,
        fail: bool,
        runtime_error: Option<fn() -> HeadlessRuntimeError>,
    }

    impl WireBackend {
        fn new(
            response: Option<Value>,
            fail: bool,
            runtime_error: Option<fn() -> HeadlessRuntimeError>,
        ) -> Arc<Self> {
            Arc::new(Self {
                calls: AtomicUsize::new(0),
                response,
                last_metadata: Default::default(),
                last_lease_id: Default::default(),
                methods: Default::default(),
                fail,
                runtime_error,
            })
        }

        fn call_count(&self) -> usize {
            self.calls.load(Ordering::SeqCst)
        }
    }

    #[async_trait::async_trait]
    impl XcodeMcpBackend for WireBackend {
        async fn forward_json_rpc(
            &self,
            context: XcodeMcpBackendRequestContext,
            request: Value,
        ) -> anyhow::Result<Value> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            *self.last_lease_id.lock().unwrap() = Some(context.lease_id);
            self.methods.lock().unwrap().push(
                request
                    .get("method")
                    .and_then(Value::as_str)
                    .unwrap_or("<missing>")
                    .to_string(),
            );
            *self.last_metadata.lock().unwrap() = request.pointer("/params/_meta").cloned();
            if let Some(error) = self.runtime_error {
                return Err(anyhow::Error::new(error())
                    .context("backend /private/runtime secret-token lease-private"));
            }
            if self.fail {
                anyhow::bail!("backend /private/runtime secret-token lease-private");
            }
            Ok(self.response.clone().unwrap_or_else(|| {
                json!({
                    "jsonrpc": "2.0", "id": request.get("id").cloned().unwrap_or_default(),
                    "result": {}
                })
            }))
        }
    }

    fn base_pool_config(allow_build_only: bool) -> XcodeMcpBridgePoolConfig {
        XcodeMcpBridgePoolConfig {
            base_url: "http://127.0.0.1:8123/xcode-mcp".to_string(),
            first_connect_timeout: Duration::from_secs(60),
            tool_allowlists_by_hash: if allow_build_only {
                BTreeMap::from([(
                    "build-only".to_string(),
                    BTreeSet::from(["xcode.build".to_string()]),
                )])
            } else {
                BTreeMap::new()
            },
            ..Default::default()
        }
    }

    async fn attach_lease(
        pool: &XcodeMcpBridgePool,
        allowlist_hash: Option<&str>,
    ) -> (String, String) {
        let mut req = brokered_xcode_request();
        if let Some(hash) = allowlist_hash {
            let ResolvedMcpServerTransport::XcodeBrokerIntent { intent } =
                &mut req.mcp_servers[0].transport
            else {
                panic!("expected broker intent");
            };
            intent.resolved_tool_allowlist_hash = Some(hash.to_string());
        }
        let attachment = pool.attach_brokered_xcode_leases(&req).await.unwrap();
        let ResolvedMcpServerTransport::Http { headers, .. } =
            &attachment.request.mcp_servers[0].transport
        else {
            panic!("HTTP lease expected");
        };
        (
            attachment.lease_ids[0].clone(),
            headers["Authorization"].clone(),
        )
    }

    struct WireHarness {
        app: Router,
        lease: String,
        auth: String,
        backend: Arc<WireBackend>,
    }

    impl WireHarness {
        async fn new(response: Option<Value>, fail: bool) -> Self {
            Self::with_backend(WireBackend::new(response, fail, None)).await
        }

        async fn with_backend(backend: Arc<WireBackend>) -> Self {
            let pool = Arc::new(XcodeMcpBridgePool::new_with_sink_and_backend(
                XcodeMcpBridgePoolConfig {
                    first_connect_timeout: Duration::from_secs(60),
                    ..Default::default()
                },
                Arc::new(NoopXcodeRuntimeObservationSink),
                backend.clone(),
            ));
            let (lease, auth) = attach_lease(&pool, None).await;
            Self {
                app: routes(pool),
                lease,
                auth,
                backend,
            }
        }

        async fn post(&self, body: impl Into<Body>) -> Response {
            post_req(&self.app, &self.lease, Some(&self.auth), body).await
        }

        async fn ok(&self, body: impl Into<Body>) -> Value {
            let response = self.post(body).await;
            assert_eq!(response.status(), StatusCode::OK);
            response_json(response).await
        }

        async fn err(
            &self,
            body: impl Into<Body>,
            status: StatusCode,
            id: Value,
            code: i64,
            reason: &str,
        ) -> Value {
            assert_post_err(
                &self.app,
                &self.lease,
                &self.auth,
                body,
                status,
                id,
                code,
                reason,
            )
            .await
        }

        async fn bad_req(&self, body: impl Into<Body>, id: Value) -> Value {
            self.err(body, StatusCode::BAD_REQUEST, id, -32600, "request_invalid")
                .await
        }

        async fn rpc_err(&self, body: impl Into<Body>, id: Value, code: i64) -> Value {
            self.err(body, StatusCode::OK, id, code, "request_invalid")
                .await
        }

        async fn invalid_params(&self, body: impl Into<Body>, id: Value) -> Value {
            self.rpc_err(body, id, -32602).await
        }

        fn calls(&self) -> usize {
            self.backend.call_count()
        }
    }

    async fn route_pool(
        build_only: bool,
        backend: Option<Arc<WireBackend>>,
    ) -> (Arc<XcodeMcpBridgePool>, Router, String, String) {
        let cfg = base_pool_config(build_only);
        let pool = Arc::new(match backend {
            Some(b) => XcodeMcpBridgePool::new_with_sink_and_backend(
                cfg,
                Arc::new(NoopXcodeRuntimeObservationSink),
                b,
            ),
            None => XcodeMcpBridgePool::new(cfg),
        });
        let (lease, auth) = attach_lease(&pool, build_only.then_some("build-only")).await;
        (pool.clone(), routes(pool), lease, auth)
    }

    fn assert_disabled_health(body: &Value, reason: &str, msg: &str) {
        assert_eq!(body["state"], "disabled");
        assert_eq!(body["reason_code"], reason);
        assert_eq!(body["operator_message"], msg);
        assert_eq!(body["can_acquire_new_xcode_leases"], false);
        assert_eq!(body["active_lease_count"], 0);
    }

    async fn post_req(
        app: &Router,
        lease: &str,
        bearer: Option<&str>,
        body: impl Into<Body>,
    ) -> Response {
        let mut req = Request::builder()
            .method("POST")
            .uri(format!("/xcode-mcp/{lease}"));
        if let Some(bearer) = bearer {
            req = req.header("authorization", bearer);
        }
        app.clone()
            .oneshot(req.body(body.into()).unwrap())
            .await
            .unwrap()
    }

    async fn assert_post_err(
        app: &Router,
        lease: &str,
        bearer: &str,
        body: impl Into<Body>,
        status: StatusCode,
        id: Value,
        code: i64,
        reason: &str,
    ) -> Value {
        let response = post_req(app, lease, Some(bearer), body).await;
        assert_eq!(response.status(), status);
        let parsed = response_json(response).await;
        assert_wire_error(&parsed, id, code, reason);
        parsed
    }

    async fn health_get(pool: Arc<XcodeMcpBridgePool>) -> Value {
        let response = routes(pool)
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri("/xcode-mcp/health")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        response_json(response).await
    }

    fn assert_wire_error(body: &Value, id: Value, code: i64, reason: &str) {
        assert_eq!(body["id"], id);
        assert_eq!(body["error"]["code"], code);
        assert_eq!(body["error"]["data"]["code"], reason);
        let data = body["error"]["data"].as_object().expect("typed error data");
        assert_eq!(data.len(), 5);
        assert_eq!(data["schema_version"], 1);
        assert!(data["attempt_id"].is_null());
        assert!(data["retry"].is_string() && data["binding_state"].is_string());
        let message = body["error"]["message"].as_str().unwrap();
        assert!(!message.is_empty() && message.len() <= 512);
        for private in ["/private/runtime", "secret-token", "lease-private"] {
            assert!(!body.to_string().contains(private));
        }
    }

    #[tokio::test]
    async fn wire_rejects_duplicate_keys_before_value_and_dispatch() {
        let h = WireHarness::new(None, false).await;
        for body in [
            r#"{"jsonrpc":"2.0","id":1,"id":2,"method":"ping"}"#,
            r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"read","arguments":{"path":"a","path":"b"}}}"#,
            r#"{"jsonrpc":"2.0","id":1,"method":"ping","method":"tools/call"}"#,
        ] {
            h.bad_req(body, json!(null)).await;
        }
        assert_eq!(h.calls(), 0);
    }

    #[tokio::test]
    async fn wire_rejects_invalid_envelopes_and_recovers_only_valid_ids() {
        let h = WireHarness::new(None, false).await;
        let long_id = format!(
            r#"{{"jsonrpc":"2.0","id":"{}","method":"ping"}}"#,
            "a".repeat(257)
        );
        for body in [
            "[]",
            "null",
            r#"{"jsonrpc":"2.0","id":null,"method":"ping"}"#,
            r#"{"jsonrpc":"2.0","id":1.5,"method":"ping"}"#,
            r#"{"jsonrpc":"2.0","id":true,"method":"ping"}"#,
            r#"{"jsonrpc":"2.0","id":"","method":"ping"}"#,
            &long_id,
            r#"{"jsonrpc":"2.0","method":"tools/call","params":{"name":"read","arguments":{}}}"#,
            r#"{"jsonrpc":"2.0","method":"ping"}"#,
            r#"{"jsonrpc":"2.0","id":9007199254740992,"method":"ping"}"#,
            r#"{"jsonrpc":"2.0","id":-9007199254740992,"method":"ping"}"#,
        ] {
            h.bad_req(body.to_owned(), json!(null)).await;
        }
        for (body, id) in [
            (
                r#"{"jsonrpc":"1.0","id":"kept","method":"ping"}"#,
                json!("kept"),
            ),
            (
                r#"{"jsonrpc":"2.0","id":2,"method":"ping","extra":true}"#,
                json!(2),
            ),
            (
                r#"{"jsonrpc":"2.0","id":3,"method":"ping","result":{}}"#,
                json!(3),
            ),
            (
                r#"{"jsonrpc":"2.0","id":4,"method":"notifications/initialized"}"#,
                json!(4),
            ),
            (
                r#"{"jsonrpc":"2.0","id":5,"method":"notifications/cancelled","params":{"requestId":1}}"#,
                json!(5),
            ),
            (
                r#"{"jsonrpc":"2.0","id":6,"method":"notifications/progress","params":{"progressToken":1,"progress":0}}"#,
                json!(6),
            ),
        ] {
            h.bad_req(body, id).await;
        }
        assert_eq!(h.calls(), 0);
    }

    #[tokio::test]
    async fn wire_rejects_unknown_methods_and_provider_callbacks_without_dispatch() {
        let h = WireHarness::new(None, false).await;
        for method in [
            "arbitrary",
            "roots/list",
            "sampling/createMessage",
            "elicitation/create",
            "resources/read",
        ] {
            let body = json!({"jsonrpc":"2.0","id":"request","method":method}).to_string();
            h.rpc_err(body, json!("request"), -32601).await;
        }
        assert_eq!(h.calls(), 0);
    }

    #[tokio::test]
    async fn wire_rejects_malformed_params_without_dispatch() {
        let h = WireHarness::new(None, false).await;
        for (method, params) in [
            ("tools/call", json!(null)),
            ("tools/call", json!([])),
            ("tools/call", json!({"toolName":"read","arguments":{}})),
            ("tools/call", json!({"name":"","arguments":{}})),
            ("tools/call", json!({"name":"read"})),
            ("tools/call", json!({"name":"read","arguments":[]})),
            (
                "tools/call",
                json!({"name":"read","arguments":{},"extra":true}),
            ),
            ("tools/list", json!({"cursor":null})),
            ("ping", json!({"extra":true})),
            ("initialize", json!({"protocolVersion":true})),
        ] {
            let body = json!({"jsonrpc":"2.0","id":8,"method":method,"params":params}).to_string();
            h.invalid_params(body, json!(8)).await;
        }
        assert_eq!(h.calls(), 0);
    }

    #[tokio::test]
    async fn wire_accepts_known_empty_elicitation_advertisements() {
        let h = WireHarness::new(None, false).await;
        let mut init = json!({
            "jsonrpc": "2.0", "id": 12, "method": "initialize", "params": {
                "protocolVersion": "2025-11-25",
                "clientInfo": {"name": "Antigravity", "version": "1.5.25"},
                "capabilities": {"elicitation": {"form": {}, "url": {}}, "roots": {"listChanged": true}}
            }
        });
        for allowed in [json!({"form": {}, "url": {}}), json!({})] {
            init["params"]["capabilities"]["elicitation"] = allowed;
            assert_eq!(
                h.ok(init.to_string()).await,
                json!({"jsonrpc": "2.0", "id": 12, "result": {}})
            );
        }
        for denied in [
            json!({"url": {"other": true}}),
            json!({"form": true}),
            json!({"unexpected": {}}),
        ] {
            init["params"]["capabilities"]["elicitation"] = denied;
            h.invalid_params(init.to_string(), json!(12)).await;
        }
        assert_eq!(h.calls(), 2);
    }

    #[tokio::test]
    async fn wire_accepts_bounded_antigravity_tool_call_metadata() {
        let h = WireHarness::new(None, false).await;
        let mut call = json!({
            "jsonrpc": "2.0", "id": 11, "method": "tools/call", "params": {
                "name": "XcodeRead", "arguments": {"filePath": "Fixture/Sentinel.txt"},
                "_meta": {
                    "antigravity.google/artifacts_dir": "/tmp/synthetic-agy-artifacts",
                    "antigravity.google/conversation_id": "synthetic-conversation",
                    "antigravity.google/root_conversation_id": "synthetic-root-conversation",
                    "progressToken": "synthetic-progress"
                }
            }
        });
        assert_eq!(
            h.ok(call.to_string()).await,
            json!({"jsonrpc": "2.0", "id": 11, "result": {}})
        );
        assert_eq!(
            *h.backend.last_metadata.lock().unwrap(),
            Some(json!({"progressToken": "synthetic-progress"}))
        );

        call["params"]["_meta"]["antigravity.google/unknown"] = json!("synthetic");
        h.invalid_params(call.to_string(), json!(11)).await;

        call["params"]["_meta"]
            .as_object_mut()
            .unwrap()
            .remove("antigravity.google/unknown");
        call["params"]["_meta"]["antigravity.google/artifacts_dir"] = json!("x".repeat(4097));
        h.invalid_params(call.to_string(), json!(11)).await;
        assert_eq!(h.calls(), 1);
    }

    #[tokio::test]
    async fn wire_preserves_bounded_ids_and_accepts_only_known_notifications() {
        let h = WireHarness::new(None, false).await;
        for id in [
            json!(0),
            json!(-9007199254740991_i64),
            json!(9007199254740991_i64),
            json!("a".repeat(256)),
        ] {
            let req = json!({"jsonrpc":"2.0","id":id,"method":"ping"}).to_string();
            assert_eq!(
                h.ok(req).await,
                json!({"jsonrpc":"2.0","id":id,"result":{}})
            );
        }
        for body in [
            json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
            json!({"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":1,"reason":"cancelled"}}),
            json!({"jsonrpc":"2.0","method":"notifications/progress","params":{"progressToken":"p","progress":1,"total":2,"message":"working"}}),
        ] {
            let response = h.post(body.to_string()).await;
            assert_eq!(response.status(), StatusCode::ACCEPTED);
            assert!(to_bytes(response.into_body(), 1024)
                .await
                .unwrap()
                .is_empty());
        }
    }

    #[tokio::test]
    async fn wire_sanitizes_parse_auth_and_backend_errors() {
        let h = WireHarness::new(None, true).await;
        h.err(
            b"\xff".to_vec(),
            StatusCode::BAD_REQUEST,
            json!(null),
            -32700,
            "request_invalid",
        )
        .await;
        for target in [&h.lease, "lease-private"] {
            assert_post_err(
                &h.app,
                target,
                "Bearer secret-token",
                "invalid",
                StatusCode::UNAUTHORIZED,
                json!(null),
                -32000,
                "unauthorized",
            )
            .await;
        }
        let body = h
            .err(
                r#"{"jsonrpc":"2.0","id":"kept","method":"ping"}"#,
                StatusCode::OK,
                json!("kept"),
                -32003,
                "service_unavailable",
            )
            .await;
        assert!(!body.to_string().contains(&h.lease));
        assert_eq!(h.calls(), 1);
    }

    #[tokio::test]
    async fn wire_maps_typed_runtime_errors_without_retry_or_private_context() {
        use HeadlessRuntimeError as E;
        async fn check(error: fn() -> HeadlessRuntimeError, reason: &str, state: &str, msg: &str) {
            let (status, rpc) = if reason == "permission_denied" {
                (StatusCode::FORBIDDEN, -32004)
            } else {
                (StatusCode::OK, -32003)
            };
            let h = WireHarness::with_backend(WireBackend::new(None, false, Some(error))).await;
            let req = r#"{"jsonrpc":"2.0","id":"correlated","method":"ping"}"#;
            let body = h.err(req, status, json!("correlated"), rpc, reason).await;
            assert_eq!(body["error"]["data"]["retry"], "never");
            assert_eq!(body["error"]["data"]["binding_state"], state);
            assert_eq!(body["error"]["message"], msg);
            assert!(!body.to_string().contains(&h.lease) && h.calls() == 1);
        }
        check(
            || E::PermissionDenied,
            "permission_denied",
            "action_required",
            "Xcode permission denied",
        )
        .await;
        check(
            || E::InactiveInvocation,
            "workspace_stale",
            "revoked",
            "Xcode invocation inactive",
        )
        .await;
        check(
            || E::ProjectHeld,
            "outcome_unknown",
            "action_required",
            "Xcode project held",
        )
        .await;
        check(
            || E::OutcomeUnknown,
            "outcome_unknown",
            "action_required",
            "Xcode effect outcome unknown",
        )
        .await;
        check(
            || E::AlreadyRecorded,
            "operation_conflict",
            "unknown",
            "Xcode effect already recorded",
        )
        .await;
    }

    #[tokio::test]
    async fn wire_never_passes_through_backend_errors_callbacks_or_mismatched_ids() {
        for payload in [
            json!({"jsonrpc":"2.0","id":7,"error":{"code":-32099,"message":"/private/runtime secret-token lease-private"}}),
            json!({"jsonrpc":"2.0","id":7,"method":"sampling/createMessage","params":{}}),
            json!({"jsonrpc":"2.0","id":8,"result":{}}),
        ] {
            let h = WireHarness::new(Some(payload), false).await;
            let body = h.ok(r#"{"jsonrpc":"2.0","id":7,"method":"ping"}"#).await;
            assert_eq!(body["id"], 7);
            assert_eq!(body["error"]["code"], -32003);
            assert!(body["error"]["data"].is_object());
            assert!(!body.to_string().contains("secret-token") && body.get("method").is_none());
        }
    }

    #[tokio::test]
    async fn wire_public_health_is_closed_bounded_and_redacted() {
        let pool = Arc::new(XcodeMcpBridgePool::new(XcodeMcpBridgePoolConfig {
            pool_id: "/private/runtime secret-token lease-private".to_owned(),
            broker_disabled: true,
            max_queued_leases: usize::MAX,
            ..Default::default()
        }));
        let body = health_get(pool).await;
        assert_eq!(body["state"], "disabled");
        assert_eq!(body["headless_runtime_schema_versions"], json!([1]));
        assert!(body.get("pool_id").is_none());
        assert!(body["max_queued_leases"].as_u64().unwrap() <= u32::MAX as u64);
        assert_eq!(body.as_object().unwrap().len(), 18);
        for private in [
            "/private/runtime",
            "secret-token",
            "lease-private",
            "uid",
            "pid",
            "project_path",
            "activeWorkspaces",
        ] {
            assert!(!body.to_string().contains(private));
        }
    }

    #[tokio::test]
    async fn xcode_mcp_route_requires_matching_lease_bearer_and_marks_active() {
        let (pool, app, lease_id, auth) = route_pool(false, None).await;
        let ping = r#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#;
        assert_eq!(
            post_req(&app, &lease_id, None, ping).await.status(),
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            pool.lease_state(&lease_id).await,
            Some(XcodeMcpLeaseState::Reserved)
        );
        let req = r#"{"jsonrpc":"2.0","id":7,"method":"ping"}"#;
        assert_post_err(
            &app,
            &lease_id,
            &auth,
            req,
            StatusCode::OK,
            json!(7),
            -32003,
            "service_unavailable",
        )
        .await;
        assert_eq!(
            pool.lease_state(&lease_id).await,
            Some(XcodeMcpLeaseState::Active)
        );
    }

    #[tokio::test]
    async fn xcode_mcp_health_preserves_authority_failure_without_disclosing_paths() {
        let pool = Arc::new(
            XcodeMcpBridgePool::new(XcodeMcpBridgePoolConfig::default())
                .with_journal_authority_failure(
                    acp::xcode_coordinator::CoordinatorError::AuthorityMismatch,
                ),
        );
        let body = health_get(pool).await;
        assert_disabled_health(
            &body,
            "xcode_journal_authority_unavailable",
            "Xcode journal authority unavailable: authority_mismatch",
        );
        assert_eq!(body["backend_session_count"], 0);
        let text = body.to_string();
        assert!(
            !text.contains("CHAINWORKS_XCODE_BROKER_DISABLED") && !text.contains("canonical_path")
        );
    }

    #[tokio::test]
    async fn xcode_mcp_health_reports_disabled_state() {
        let pool = Arc::new(XcodeMcpBridgePool::new(XcodeMcpBridgePoolConfig {
            broker_disabled: true,
            ..Default::default()
        }));
        let body = health_get(pool).await;
        assert_disabled_health(&body, "xcode_mcp_broker_disabled", "Xcode broker disabled");
        assert_eq!(body["initialize_queue_depth"], 0);
        assert!(!body["last_transition_at"].as_str().unwrap().is_empty());
        assert_eq!(
            serde_json::from_value::<XcodeBrokerHealthState>(body["state"].clone()).unwrap(),
            XcodeBrokerHealthState::Disabled
        );
    }

    #[tokio::test]
    async fn xcode_mcp_route_denies_disallowed_tool_call_before_backend_forward() {
        let (_pool, app, lease_id, auth) = route_pool(true, None).await;
        let req = r#"{"jsonrpc":"2.0","id":9,"method":"tools/call","params":{"name":"xcode.test","arguments":{}}}"#;
        assert_post_err(
            &app,
            &lease_id,
            &auth,
            req,
            StatusCode::FORBIDDEN,
            json!(9),
            -32004,
            "scope_denied",
        )
        .await;
    }

    #[tokio::test]
    async fn xcode_mcp_route_forwards_to_backend_and_filters_tools_list() {
        let backend = WireBackend::new(
            Some(
                json!({"jsonrpc":"2.0","id":11,"result":{"tools":[{"name":"xcode.build"},{"name":"xcode.test"},{"name":"xcode.clean"}]}}),
            ),
            false,
            None,
        );
        let (_pool, app, lease_id, auth) = route_pool(true, Some(backend.clone())).await;
        let req = r#"{"jsonrpc":"2.0","id":11,"method":"tools/list"}"#;
        let response = post_req(&app, &lease_id, Some(&auth), req).await;
        assert_eq!(response.status(), StatusCode::OK);
        assert!(backend
            .last_lease_id
            .lock()
            .unwrap()
            .as_deref()
            .is_some_and(|id| id.starts_with("lease-")));
        let body = response_json(response).await;
        assert_eq!(body["id"], 11);
        assert_eq!(body["result"]["tools"].as_array().unwrap().len(), 1);
        assert_eq!(body["result"]["tools"][0]["name"], "xcode.build");
    }

    #[tokio::test]
    async fn xcode_mcp_route_returns_accepted_without_body_for_notifications() {
        let backend = WireBackend::new(
            Some(json!({"jsonrpc": "2.0", "id": Value::Null, "result": Value::Null})),
            false,
            None,
        );
        let (_pool, app, lease_id, auth) = route_pool(false, Some(backend.clone())).await;
        let req = r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#;
        let response = post_req(&app, &lease_id, Some(&auth), req).await;
        assert_eq!(response.status(), StatusCode::ACCEPTED);
        assert!(to_bytes(response.into_body(), 1024 * 1024)
            .await
            .unwrap()
            .is_empty());
        assert_eq!(
            backend.methods.lock().unwrap().as_slice(),
            ["notifications/initialized"]
        );
    }

    #[tokio::test]
    async fn xcode_mcp_route_rejects_oversized_unauthenticated_body() {
        let (_pool, app, lease_id, _) = route_pool(false, None).await;
        let body = "x".repeat(XCODE_BROKER_BODY_LIMIT_BYTES + 1);
        assert_eq!(
            post_req(&app, &lease_id, None, body).await.status(),
            StatusCode::PAYLOAD_TOO_LARGE
        );
    }

    #[tokio::test]
    async fn xcode_mcp_route_rejects_oversized_authenticated_body() {
        let (_pool, app, lease_id, auth) = route_pool(false, None).await;
        let body = "x".repeat(XCODE_BROKER_BODY_LIMIT_BYTES + 1);
        assert_eq!(
            post_req(&app, &lease_id, Some(&auth), body).await.status(),
            StatusCode::PAYLOAD_TOO_LARGE
        );
    }

    async fn response_json(response: Response) -> Value {
        let bytes = to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
        serde_json::from_slice(&bytes).unwrap()
    }

    fn brokered_xcode_request() -> ExecutionRequest {
        ExecutionRequest {
            agent_execution_id: None,
            run_id: RunId::new(),
            stage_execution_id: None,
            stage_id: "stage_xcode".to_string(),
            attempt_number: 1,
            agent_id: "xcode-agent".to_string(),
            provider: "claude".to_string(),
            model: None,
            effort: None,
            workspace_root: "/tmp/workspace".to_string(),
            prompt: "use xcode".to_string(),
            worktree_root: None,
            worktree_write_enabled: false,
            worktree_strategy: None,
            provider_runtime_home: None,
            expected_output_paths: Vec::new(),
            expected_outputs: Vec::new(),
            keep_session_alive: false,
            reuse_existing_session: false,
            session_generation_id: None,
            provider_session_id: None,
            mcp_servers: vec![AcpMcpServerPayload {
                id: "xcode-broker".to_string(),
                extension_id: "xcode".to_string(),
                transport: ResolvedMcpServerTransport::XcodeBrokerIntent {
                    intent: BrokeredXcodeMcpIntent {
                        extension_id: "xcode".to_string(),
                        runtime_id: "xcode-broker".to_string(),
                        server_id: "xcode".to_string(),
                        workspace_root: Some("/tmp/workspace".to_string()),
                        xcode_pid_selector: None,
                        runtime_profile_id: Some("profile-xcode".to_string()),
                        permission_profile_id: Some("perm-xcode".to_string()),
                        resolved_tool_allowlist_hash: None,
                        provider_http_required: true,
                    },
                },
            }],
            chainworks_meta_root: None,
            legacy_broad_discovery_policy: LegacyBroadDiscoveryPolicy::Disabled,
            xcode_shim_injection_signal: false,
            requires_xcode_host_execution: false,
            owner_kind: "stage_execution".to_string(),
            owner_id: None,
            origin_stage_id: None,
            origin_stage_execution_id: None,
            mediation_record_id: None,
            toolchain_home: None,
            toolchain_go_scope_enabled: false,
            approved_metadata_root: None,
            p079_repair_canonical_paths: None,
            input_manifest: None,
        }
    }
}
