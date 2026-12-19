//! Failed-serve mode (Proposal 042 §8.7).
//!
//! When migration preflight, PID lock (recoverable path), or crash-budget
//! exhaustion hits, the daemon MUST NOT exit before HTTP bind — AC-12
//! requires `/health`, `/ready`, and `daemonStatus` to report the
//! terminal failure. This module provides a minimal axum router that
//! binds the read-only status surfaces and refuses every other request
//! with a typed error envelope until SIGTERM.

use std::net::SocketAddr;
use std::str::FromStr;

use anyhow::Result;
use axum::{
    extract::Extension,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Json},
    routing::{any, get, post},
    Router,
};
use engine::lifecycle_reporter::LifecycleReporter;
use serde_json::{json, Value};
use tracing::{info, warn};

/// Minimal router for failed-serve mode (P042 §8.7). Serves `/health`,
/// `/ready`, a `daemonStatus`-only GraphQL passthrough on `/graphql`,
/// and a JSON-RPC–shaped `/mcp` refusal. Every other route returns a
/// typed HTTP 503 error envelope.
pub fn build_failed_serve_router(
    reporter: LifecycleReporter,
    principal_table: auth::LivePrincipalTable,
) -> Router {
    build_failed_serve_router_with_principal_source(reporter, principal_table)
}

pub fn build_failed_serve_router_with_principal_source(
    reporter: LifecycleReporter,
    principal_source: auth::LivePrincipalSource,
) -> Router {
    Router::new()
        .route("/health", get(status_fallback))
        .route("/ready", get(status_fallback))
        .route("/graphql", post(graphql_daemon_status_only))
        .route("/mcp", post(mcp_refuse_handler))
        .fallback(any(refuse_handler))
        .layer(Extension(reporter))
        .layer(Extension(principal_source))
}

async fn status_fallback(Extension(reporter): Extension<LifecycleReporter>) -> impl IntoResponse {
    (StatusCode::SERVICE_UNAVAILABLE, Json(reporter.snapshot()))
}

fn resolve_principal_class(
    headers: &HeaderMap,
    principal_source: &auth::LivePrincipalSource,
) -> Option<auth::PrincipalClass> {
    let auth_header = headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    auth::extract_bearer_token(auth_header)
        .ok()
        .and_then(|token| principal_source.resolve_bearer(token).ok())
        .map(|p| p.class)
}

/// MEDIUM-001: backup_path and full failure detail are only disclosed to
/// Operator-class principals; other authenticated callers receive kind only.
fn failure_payload(status: &domain::lifecycle::DaemonStatus, is_operator: bool) -> Option<Value> {
    status.failure.as_ref().map(|f| {
        if is_operator {
            json!({
                "kind": f.kind.to_string(),
                "detail": f.detail,
                "backup_path": f.backup_path,
            })
        } else {
            json!({ "kind": f.kind.to_string() })
        }
    })
}

/// P042 §8.7 / R13 API-001 daemonStatus-only GraphQL passthrough.
async fn graphql_daemon_status_only(
    Extension(reporter): Extension<LifecycleReporter>,
    Extension(principal_source): Extension<auth::LivePrincipalSource>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> impl IntoResponse {
    let Some(class) = resolve_principal_class(&headers, &principal_source) else {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({
                "error": "unauthorized",
                "detail": "failed-serve /graphql requires a valid bearer principal",
            })),
        )
            .into_response();
    };
    let is_operator = matches!(class, auth::PrincipalClass::Operator);

    let text = std::str::from_utf8(&body).unwrap_or_default();
    let query = serde_json::from_slice::<Value>(&body)
        .ok()
        .and_then(|v| v.get("query").and_then(Value::as_str).map(str::to_string))
        .unwrap_or_else(|| text.to_string());

    let lower = query.to_lowercase();
    let is_daemon_status_only = query.contains("daemonStatus")
        && !lower.contains("mutation")
        && !lower.contains("subscription");
    if !is_daemon_status_only {
        return refusal_response(reporter.snapshot(), is_operator);
    }

    let snapshot = reporter.snapshot();
    let json_str = if is_operator {
        serde_json::to_string(&snapshot).unwrap_or_else(|_| "{}".to_string())
    } else {
        "{}".to_string()
    };
    let body = json!({
        "data": {
            "daemonStatus": {
                "state": snapshot.state.to_string(),
                "schemaVersion": snapshot.schema_version,
                "binarySchemaVersion": snapshot.binary_schema_version,
                "buildSha": snapshot.build_sha,
                "startedAt": snapshot.started_at.map(|t| t.to_rfc3339()),
                "lastStateChangeAt": snapshot.last_state_change_at.to_rfc3339(),
                "restartCountSinceBoot": snapshot.restart_count_since_boot,
                "pid": snapshot.pid,
                "json": json_str,
            }
        }
    });
    (StatusCode::OK, Json(body)).into_response()
}

/// SEC-002: catch-all returns minimal state without disclosing failure detail or backup_path.
async fn refuse_handler(Extension(reporter): Extension<LifecycleReporter>) -> impl IntoResponse {
    let status = reporter.snapshot();
    (
        StatusCode::SERVICE_UNAVAILABLE,
        Json(json!({
            "error": "daemon_in_failed_state",
            "state": status.state.to_string(),
        })),
    )
        .into_response()
}

/// R13 API-002 / SEC-P081: JSON-RPC `-32000` refusal for `/mcp` (202 for notifications).
async fn mcp_refuse_handler(
    Extension(reporter): Extension<LifecycleReporter>,
    Extension(principal_source): Extension<auth::LivePrincipalSource>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> impl IntoResponse {
    let id = serde_json::from_slice::<Value>(&body)
        .ok()
        .and_then(|v| v.get("id").cloned())
        .unwrap_or(Value::Null);
    if id.is_null() {
        return (StatusCode::ACCEPTED, ()).into_response();
    }

    let resolved_class = resolve_principal_class(&headers, &principal_source);
    let snapshot = reporter.snapshot();
    let failure = resolved_class.and_then(|class| {
        failure_payload(&snapshot, matches!(class, auth::PrincipalClass::Operator))
    });
    let body = json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": {
            "code": -32000,
            "message": "daemon_in_failed_state",
            "data": {
                "state": snapshot.state.to_string(),
                "failure": failure,
            }
        }
    });
    (StatusCode::OK, Json(body)).into_response()
}

fn refusal_response(
    status: domain::lifecycle::DaemonStatus,
    is_operator: bool,
) -> axum::response::Response {
    let failure = failure_payload(&status, is_operator).unwrap_or(Value::Null);
    (
        StatusCode::SERVICE_UNAVAILABLE,
        Json(json!({
            "error": "daemon_in_failed_state",
            "failure": failure,
        })),
    )
        .into_response()
}

/// Bind the failed-serve router on `addr` and block until the listener errors or SIGTERM.
pub async fn serve_failed_state(
    reporter: LifecycleReporter,
    principal_table: auth::PrincipalTable,
    addr: &str,
) -> Result<()> {
    let sock_addr =
        SocketAddr::from_str(addr).unwrap_or_else(|_| SocketAddr::from(([127, 0, 0, 1], 4000)));
    info!(
        addr = %sock_addr,
        state = %reporter.snapshot().state,
        "failed-serve mode: binding minimal status-only router"
    );
    let listener = tokio::net::TcpListener::bind(sock_addr).await?;
    serve_failed_state_with_listener(
        reporter,
        auth::LivePrincipalTable::new(principal_table),
        listener,
    )
    .await
}

/// Same as [`serve_failed_state`] using a pre-bound listener (P042 §7.3 / §8.7).
pub async fn serve_failed_state_with_listener(
    reporter: LifecycleReporter,
    principal_table: auth::LivePrincipalTable,
    listener: tokio::net::TcpListener,
) -> Result<()> {
    serve_failed_state_with_live_principal_source(reporter, principal_table, listener).await
}

pub async fn serve_failed_state_with_live_principal_source(
    reporter: LifecycleReporter,
    principal_source: auth::LivePrincipalSource,
    listener: tokio::net::TcpListener,
) -> Result<()> {
    let addr = listener.local_addr().ok();
    let router =
        build_failed_serve_router_with_principal_source(reporter.clone(), principal_source);
    info!(
        addr = ?addr,
        state = %reporter.snapshot().state,
        "failed-serve mode: serving minimal status-only router on pre-bound listener"
    );
    if let Err(e) = axum::serve(listener, router).await {
        warn!("failed-serve axum::serve exited: {e}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::{to_bytes, Body};
    use axum::http::Request;
    use domain::lifecycle::FailureKind;
    use engine::event_bus;
    use tower::util::ServiceExt;

    const TEST_TOKEN: &str = "test-token-xxxxxxxxxxxxxxxxxxxxx";
    const TEST_BEARER: &str = "Bearer test-token-xxxxxxxxxxxxxxxxxxxxx";
    const OBSERVER_TOKEN: &str = "observer-token-xxxxxxxxxxxxxxxxxx";
    const OBSERVER_BEARER: &str = "Bearer observer-token-xxxxxxxxxxxxxxxxxx";

    fn test_reporter_failed() -> LifecycleReporter {
        let reporter = LifecycleReporter::new(14, "test", event_bus::new_bus(16));
        reporter.set_failed(
            FailureKind::MigrationFailed,
            "synthetic",
            Some("/tmp/db.backup".into()),
        );
        reporter
    }

    fn failed_router(source: auth::LivePrincipalSource) -> Router {
        build_failed_serve_router_with_principal_source(test_reporter_failed(), source)
    }

    fn default_router() -> Router {
        build_failed_serve_router(
            test_reporter_failed(),
            auth::LivePrincipalTable::new(auth::PrincipalTable::test_fixture()),
        )
    }

    async fn call_req(
        router: Router,
        method: &str,
        path: &str,
        body: Body,
        bearer: Option<&str>,
    ) -> (StatusCode, Value) {
        let mut req = Request::builder()
            .method(method)
            .uri(path)
            .header("content-type", "application/json");
        if let Some(auth) = bearer {
            req = req.header("authorization", auth);
        }
        let response = router.oneshot(req.body(body).unwrap()).await.unwrap();
        let code = response.status();
        let bytes = to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
        (code, serde_json::from_slice(&bytes).unwrap_or_default())
    }

    async fn post_gql(router: Router, query: &str, bearer: Option<&str>) -> (StatusCode, Value) {
        call_req(
            router,
            "POST",
            "/graphql",
            Body::from(json!({ "query": query }).to_string()),
            bearer,
        )
        .await
    }

    async fn post_mcp(
        router: Router,
        id: Option<u64>,
        bearer: Option<&str>,
    ) -> (StatusCode, Value) {
        let payload = match id {
            Some(id) => json!({ "jsonrpc": "2.0", "id": id, "method": "tools/list", "params": {} }),
            None => json!({ "jsonrpc": "2.0", "method": "tools/list", "params": {} }),
        };
        call_req(
            router,
            "POST",
            "/mcp",
            Body::from(payload.to_string()),
            bearer,
        )
        .await
    }

    #[tokio::test]
    async fn sec_high_001_failed_serve_observes_live_principal_revocation() {
        let source = auth::LivePrincipalSource::new(auth::PrincipalTable::test_fixture());
        let router = failed_router(source.clone());

        let (status, json) = post_gql(
            router.clone(),
            "{ daemonStatus { state } }",
            Some(TEST_BEARER),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert!(
            json.get("data").is_some(),
            "authorized diagnostic read: {json}"
        );

        for table in [
            auth::PrincipalTable::test_fixture_with_class(
                OBSERVER_TOKEN,
                "test-operator",
                auth::PrincipalClass::Observer,
            ),
            auth::PrincipalTable::test_fixture_disabled_token(TEST_TOKEN, "test-operator"),
        ] {
            source.update(table);
            let (status, json) = post_gql(
                router.clone(),
                "{ daemonStatus { state } }",
                Some(TEST_BEARER),
            )
            .await;
            assert_eq!(status, StatusCode::UNAUTHORIZED);
            assert_eq!(json["error"], "unauthorized");
        }

        source.update(auth::PrincipalTable::test_fixture_with_class(
            TEST_TOKEN,
            "test-operator",
            auth::PrincipalClass::Observer,
        ));
        let (status, json) = post_mcp(router, Some(82), Some(TEST_BEARER)).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(json["error"]["code"], -32000);
        assert_eq!(json["error"]["data"]["state"], "failed");
        assert!(
            json["error"]["data"].get("backup_path").is_none(),
            "re-scoped Observer must not receive operator-only backup path: {json}"
        );
    }

    #[tokio::test]
    async fn test_failed_serve_health_returns_503_with_failure() {
        let (code, body) = call_req(default_router(), "GET", "/health", Body::empty(), None).await;
        assert_eq!(code, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(body["state"], "failed");
        assert_eq!(body["failure"]["kind"], "migration_failed");
        assert_eq!(body["failure"]["backup_path"], "/tmp/db.backup");
    }

    #[tokio::test]
    async fn test_failed_serve_ready_returns_503_with_failure() {
        let (code, body) = call_req(default_router(), "GET", "/ready", Body::empty(), None).await;
        assert_eq!(code, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(body["state"], "failed");
    }

    #[tokio::test]
    async fn test_failed_serve_mutation_refused_with_typed_envelope() {
        let (code, body) = post_gql(
            default_router(),
            "mutation { startRun(ideaId: \"x\") { journalId } }",
            Some(TEST_BEARER),
        )
        .await;
        assert_eq!(code, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(body["error"], "daemon_in_failed_state");
        assert_eq!(body["failure"]["kind"], "migration_failed");
    }

    #[tokio::test]
    async fn test_failed_serve_graphql_rejects_missing_authorization() {
        let (code, body) = post_gql(default_router(), "{ daemonStatus { state } }", None).await;
        assert_eq!(code, StatusCode::UNAUTHORIZED);
        assert_eq!(body["error"], "unauthorized");
        assert!(body.get("failure").is_none());
    }

    #[tokio::test]
    async fn test_failed_serve_graphql_rejects_unknown_bearer_token() {
        let (code, _body) = post_gql(
            default_router(),
            "{ daemonStatus { state } }",
            Some("Bearer definitely-not-a-real-token"),
        )
        .await;
        assert_eq!(code, StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn p082_failed_serve_uses_live_principal_table_after_reload() {
        let live = auth::LivePrincipalTable::new(auth::PrincipalTable::test_fixture());

        live.update(auth::PrincipalTable::test_fixture_with_class(
            OBSERVER_TOKEN,
            "observer-after-reload",
            auth::PrincipalClass::Observer,
        ));
        let (code, body) = post_gql(
            failed_router(live.clone()),
            "{ daemonStatus { state json } }",
            Some(TEST_BEARER),
        )
        .await;
        assert_eq!(code, StatusCode::UNAUTHORIZED);
        assert_eq!(body["error"], "unauthorized");

        live.update(auth::PrincipalTable::test_fixture_disabled_token(
            TEST_TOKEN,
            "test-operator",
        ));
        let (_code, body) =
            post_mcp(failed_router(live.clone()), Some(17), Some(TEST_BEARER)).await;
        assert!(
            body["error"]["data"]["failure"].is_null(),
            "disabled bearer must not be treated as authenticated after failed-serve reload"
        );

        live.update(auth::PrincipalTable::test_fixture_with_class(
            TEST_TOKEN,
            "test-operator",
            auth::PrincipalClass::Observer,
        ));
        let (_code, body) = post_mcp(failed_router(live), Some(17), Some(TEST_BEARER)).await;
        assert_eq!(body["error"]["data"]["failure"]["kind"], "migration_failed");
        assert!(
            body["error"]["data"]["failure"]["backup_path"].is_null(),
            "re-scoped Observer bearer must not retain startup Operator diagnostics"
        );
    }

    #[tokio::test]
    async fn test_failed_serve_daemon_status_query_resolves_with_snapshot() {
        let (code, body) = post_gql(
            default_router(),
            "{ daemonStatus { state binarySchemaVersion json } }",
            Some(TEST_BEARER),
        )
        .await;
        assert_eq!(code, StatusCode::OK);
        assert_eq!(body["data"]["daemonStatus"]["state"], "failed");
        assert_eq!(body["data"]["daemonStatus"]["binarySchemaVersion"], 14);
        let parsed: Value =
            serde_json::from_str(body["data"]["daemonStatus"]["json"].as_str().unwrap()).unwrap();
        assert_eq!(parsed["failure"]["kind"], "migration_failed");
        assert_eq!(parsed["failure"]["backup_path"], "/tmp/db.backup");
    }

    #[tokio::test]
    async fn test_failed_serve_non_status_query_refused_with_typed_envelope() {
        let (code, body) = post_gql(default_router(), "{ runs { id } }", Some(TEST_BEARER)).await;
        assert_eq!(code, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(body["error"], "daemon_in_failed_state");
    }

    #[tokio::test]
    async fn test_failed_serve_mcp_returns_jsonrpc_error_with_request_id() {
        let (code, body) = post_mcp(default_router(), Some(7), Some(TEST_BEARER)).await;
        assert_eq!(code, StatusCode::OK);
        assert_eq!(body["jsonrpc"], "2.0");
        assert_eq!(body["id"], 7);
        assert_eq!(body["error"]["code"], -32000);
        assert_eq!(body["error"]["message"], "daemon_in_failed_state");
        assert_eq!(body["error"]["data"]["state"], "failed");
        assert_eq!(body["error"]["data"]["failure"]["kind"], "migration_failed");
    }

    #[tokio::test]
    async fn test_failed_serve_mcp_rejects_unauthenticated_failure_details() {
        let (code, body) = post_mcp(default_router(), Some(42), None).await;
        assert_eq!(code, StatusCode::OK);
        assert_eq!(body["jsonrpc"], "2.0");
        assert_eq!(body["id"], 42);
        assert_eq!(body["error"]["code"], -32000);
        assert_eq!(body["error"]["data"]["state"], "failed");
        assert!(
            body["error"]["data"]["failure"].is_null(),
            "failure details must be redacted for unauthenticated MCP callers"
        );
    }

    #[tokio::test]
    async fn test_failed_serve_mcp_notification_returns_202() {
        let (code, _) = post_mcp(default_router(), None, None).await;
        assert_eq!(code, StatusCode::ACCEPTED);
    }

    #[tokio::test]
    async fn test_failed_serve_unknown_path_does_not_leak_failure_details() {
        let (code, body) = call_req(
            default_router(),
            "GET",
            "/unknown-path-xyz",
            Body::empty(),
            None,
        )
        .await;
        assert_eq!(code, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(body["error"], "daemon_in_failed_state");
        assert_eq!(body["state"], "failed");
        assert!(
            body.get("failure").is_none(),
            "catch-all must not disclose failure details to unauthenticated callers"
        );
    }

    #[tokio::test]
    async fn test_failed_serve_unknown_post_path_does_not_leak_failure_details() {
        let (code, body) = call_req(
            default_router(),
            "POST",
            "/completely-unknown",
            Body::from("{}"),
            None,
        )
        .await;
        assert_eq!(code, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(body["error"], "daemon_in_failed_state");
        assert!(
            body.get("failure").is_none(),
            "catch-all POST must not disclose failure details"
        );
    }

    #[tokio::test]
    async fn test_failed_serve_listener_variant_binds_and_serves_status() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let serve = serve_failed_state_with_listener(
                test_reporter_failed(),
                auth::LivePrincipalTable::new(auth::PrincipalTable::test_fixture()),
                listener,
            );
            let _ = tokio::time::timeout(std::time::Duration::from_secs(2), serve).await;
        });

        tokio::time::sleep(std::time::Duration::from_millis(50)).await;

        let mut stream = tokio::net::TcpStream::connect(addr).await.unwrap();
        let request = format!("GET /health HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n");
        stream.write_all(request.as_bytes()).await.unwrap();
        let mut response = Vec::new();
        let _ = tokio::time::timeout(
            std::time::Duration::from_secs(1),
            stream.read_to_end(&mut response),
        )
        .await
        .unwrap();
        let text = String::from_utf8_lossy(&response).to_string();

        assert!(
            text.starts_with("HTTP/1.1 503"),
            "expected 503, got:\n{text}"
        );
        assert!(
            text.contains("\"state\":\"failed\""),
            "expected failed state in body:\n{text}"
        );
        assert!(
            text.contains("\"kind\":\"migration_failed\""),
            "expected migration_failed kind in body:\n{text}"
        );
        server.abort();
    }

    #[tokio::test]
    async fn test_failed_serve_mcp_observer_does_not_receive_backup_path() {
        let router = failed_router(auth::LivePrincipalTable::new(
            auth::PrincipalTable::test_fixture_observer(),
        ));
        let (code, body) = post_mcp(router, Some(99), Some(OBSERVER_BEARER)).await;
        assert_eq!(code, StatusCode::OK);
        assert_eq!(body["error"]["code"], -32000);
        assert_eq!(body["error"]["data"]["state"], "failed");
        assert!(
            body["error"]["data"]["failure"]["backup_path"].is_null(),
            "observer token must not receive backup_path in MCP failure response"
        );
    }

    #[tokio::test]
    async fn test_failed_serve_mcp_operator_receives_backup_path() {
        let (code, body) = post_mcp(default_router(), Some(77), Some(TEST_BEARER)).await;
        assert_eq!(code, StatusCode::OK);
        assert_eq!(
            body["error"]["data"]["failure"]["backup_path"],
            "/tmp/db.backup"
        );
    }
}
