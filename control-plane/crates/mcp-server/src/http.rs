//! MCP Streamable HTTP transport (MCP spec 2025-03-26).
//!
//! JSON-RPC endpoint and separate, bounded binary proof streams:
//! - POST: client sends JSON-RPC request, server responds with JSON or 202.
//! - Session tracked via `Mcp-Session-Id` header.
//!
//! This runs inside the daemon's axum router — same process, same SQLite pool.

use std::sync::Arc;

use axum::body::Body;
use axum::extract::{DefaultBodyLimit, Extension, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::Router;
use tracing::info;

use crate::protocol::JsonRpcRequest;
use crate::request_context;
use crate::server::McpServer;

pub const MCP_HTTP_BODY_LIMIT_BYTES: usize = 1024 * 1024;

/// Build the axum router for MCP HTTP transport.
///
/// Mount this on the daemon's main router:
/// ```ignore
/// let app = Router::new()
///     .merge(mcp_server::http::routes(mcp))
///     .route("/graphql", ...);
/// ```
pub fn routes(mcp: Arc<McpServer>) -> Router {
    Router::new()
        .route("/mcp", post(handle_mcp_post))
        .layer(DefaultBodyLimit::max(MCP_HTTP_BODY_LIMIT_BYTES))
        .route("/mcp/runs/{run}/workflow-proofs/{stage}/{execution}/{base}/{name}/{digest}",
            axum::routing::put(crate::server::workflow_proofs::upload))
        .route("/mcp/runs/{run}/workflow-outputs/{generation}/{name}/proofs/{digest}",
            axum::routing::get(crate::server::workflow_proofs::download))
        .route("/mcp/runs/{run}/workflow-outputs/{generation}/{name}/proofs/{digest}/present",
            post(crate::server::workflow_proofs::present))
        .with_state(mcp)
}

fn p080_parser_error_response(code: &str, message: &str, detail: serde_json::Value) -> Response {
    db::metrics::increment_counter_with_label("p080_mcp_parser_rejected_total", code);
    let resp = crate::protocol::JsonRpcResponse {
        jsonrpc: "2.0".to_string(),
        id: None,
        result: Some(serde_json::json!({
            "schema_version": "p080_error_response_v1",
            "code": code,
            "message": message,
            "retry_after": null,
            "readback": null,
            "detail": detail
        })),
        error: None,
    };
    json_response(StatusCode::OK, &resp, None)
}

async fn handle_mcp_post(
    State(mcp): State<Arc<McpServer>>,
    headers: HeaderMap,
    request_id: Option<Extension<graphql_server::request_id::RequestId>>,
    body: String,
) -> Response {
    let native_received_at_ms = chrono::Utc::now().timestamp_millis();
    use db::writer::owner::trace_mono_us;
    let handler_us = trace_mono_us();
    let inbound_request_id = request_id.map(|Extension(r)| r.0);
    let trimmed = body.trim();
    if trimmed.is_empty() {
        return (StatusCode::BAD_REQUEST, "Empty body").into_response();
    }

    let raw = match crate::protocol::check_raw_request(body.as_bytes()) {
        Ok(raw) => raw,
        Err(response) => {
            return json_response(
                StatusCode::OK,
                &response.with_error_request_id(inbound_request_id.as_deref()),
                None,
            );
        }
    };
    if !raw.is_continuation && body.len() > 256 * 1024 {
        return StatusCode::PAYLOAD_TOO_LARGE.into_response();
    }

    if let Some(dup_key) = raw.duplicate_key.or_else(|| {
        (!raw.is_continuation)
            .then(|| find_duplicate_json_object_key(trimmed))
            .flatten()
    }) {
        return if dup_key == "__budget_exceeded__" {
            db::metrics::increment_counter_with_label(
                "p080_mcp_canonicalization_budget_exceeded_total",
                "scan_key_budget",
            );
            p080_parser_error_response(
                "canonicalization_budget_exceeded",
                "JSON request scan budget exceeded; request rejected to prevent duplicate-key bypass",
                serde_json::json!({ "limit": SCAN_KEY_BUDGET, "observed": "budget_exceeded" }),
            )
        } else {
            p080_parser_error_response(
                "duplicate_key",
                "JSON request contains duplicate object key; request rejected",
                serde_json::json!({ "limit": 1, "observed": 2, "duplicate_key": dup_key }),
            )
        };
    }

    let auth_start_us = trace_mono_us();
    let Some((principal, resolved_token_id)) = headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .and_then(|h| auth::extract_bearer_token(h).ok())
        .and_then(|token| {
            mcp.resolve_current_bearer(token).ok().map(|p| {
                let tid = auth::derive_token_id(token, &p.id);
                (p, Some(tid))
            })
        })
    else {
        let resp = crate::protocol::authentication_denial(None, raw.is_continuation)
            .with_error_request_id(inbound_request_id.as_deref());
        return json_response(StatusCode::OK, &resp, None);
    };

    let auth_end_us = trace_mono_us();
    // Parse JSON-RPC request
    let request: JsonRpcRequest = match serde_json::from_str(trimmed) {
        Ok(r) => r,
        Err(e) => {
            let resp =
                crate::protocol::JsonRpcResponse::error(None, -32700, format!("Parse error: {e}"))
                    .with_error_request_id(inbound_request_id.as_deref());
            return json_response(StatusCode::OK, &resp, None);
        }
    };

    let is_initialize = request.method == "initialize";
    let is_notification =
        request.id.is_none() || matches!(&request.id, Some(serde_json::Value::Null));

    // For notifications (no id), return 202 Accepted. The request-id and
    // token-id scopes are set so the downstream command journal INSERT can
    // carry the correlation ids.
    if is_notification {
        let _ = request_context::scope_request_id(
            inbound_request_id.clone(),
            request_context::scope_token_id(resolved_token_id.clone(), async {
                mcp.handle_request(request, &principal).await
            }),
        )
        .await;
        return StatusCode::ACCEPTED.into_response();
    }

    // Process the request inside the request-id and token-id scopes so tool
    // handlers and audit writers pick both ids up via task-locals.
    //
    // `rid_for_errors` keeps a copy of the id around so we can stamp
    // the final JSON-RPC response with it AFTER the scope finishes
    // (scope_request_id consumes the Option by move).
    if let Some(execution) = review_storage_submission_execution(&request) {
        tracing::info!(agent_execution_id=%execution,native_received_at_ms,
            "review_storage_native_arrival");
    }
    let list_rpc = request.params.as_ref().and_then(|params| {
        if request.method == "tools/call"
            && crate::tools::canonical_tool_name(params.get("name")?.as_str()?) == "runs.list"
        {
            request.id.as_ref()?.as_u64()
        } else {
            None
        }
    });
    let operator_tag = request.params.as_ref().and_then(|params| {
        if request.method != "tools/call" || !matches!(
            crate::tools::canonical_tool_name(params.get("name")?.as_str()?),
            "stages.retry" | "approvals.resolve"
        ) {
            return None;
        }
        Some(db::writer::owner::trace_item_id(params.pointer("/arguments/caller_request_id")?.as_str()?))
    });
    let dispatch_us = trace_mono_us();
    let rid_for_errors = inbound_request_id.clone();
    let response = request_context::scope_request_id(
        inbound_request_id,
        request_context::scope_token_id(resolved_token_id, async {
            mcp.handle_request(request, &principal).await
        }),
    )
    .await
    .with_error_request_id(rid_for_errors.as_deref());

    // On initialize, generate a session ID
    let session_id = if is_initialize {
        Some(uuid::Uuid::new_v4().to_string())
    } else {
        headers
            .get("mcp-session-id")
            .and_then(|v| v.to_str().ok())
            .map(String::from)
    };

    if is_initialize {
        info!("MCP HTTP: new session initialized");
    }

    let reply = json_response(StatusCode::OK, &response, session_id.as_deref());
    if let (Some(list_rpc), Some(ingress_us)) = (list_rpc, graphql_server::request_id::ingress_us()) {
        tracing::debug!(target:"db::pool", list_rpc, ingress_us, handler_us, auth_start_us, auth_end_us,
            dispatch_us, reply_ready_us=trace_mono_us(), "run list HTTP intervals");
    }
    if let (Some(tag), Some(ingress_us)) = (operator_tag, graphql_server::request_id::ingress_us()) {
        tracing::debug!(target:"db::pool", operator_request_hash=%tag,
            ingress_us, handler_us, auth_start_us, auth_end_us, dispatch_us,
            reply_ready_us=trace_mono_us(), "operator HTTP intervals");
    }
    reply
}

/// SEC-P080-HIGH-001: retained for unit tests; the gate was removed (all requests
/// now go through find_duplicate_json_object_key regardless of tool name).
///
/// Returns true when the raw JSON looks like a P080 tools/call by substring match.
/// This function is NOT the authoritative security gate — see find_duplicate_json_object_key.
#[allow(dead_code)]
pub(crate) fn raw_looks_like_p080_tools_call(s: &str) -> bool {
    let trimmed = s.trim_start();
    if !trimmed.starts_with('{') {
        return false;
    }
    let mentions_tools_call = trimmed.contains(r#""method":"tools/call""#)
        || trimmed.contains(r#""method": "tools/call""#)
        || trimmed.contains(r#""method":"tools\/call""#)
        || trimmed.contains(r#""method": "tools\/call""#);
    // Match both "p080." (canonical) and "p080_" (Codex alias prefix) name forms.
    let mentions_p080_tool = trimmed.contains(r#""name":"p080."#)
        || trimmed.contains(r#""name": "p080."#)
        || trimmed.contains(r#""name":"p080_"#)
        || trimmed.contains(r#""name": "p080_"#);
    mentions_tools_call && mentions_p080_tool
}

/// Maximum total keys scanned across all nested objects before stopping early.
/// Prevents DoS from crafting JSON with unbounded unique keys. Body size limit
/// (MCP_HTTP_BODY_LIMIT_BYTES) is the primary defense; this is a secondary bound.
const SCAN_KEY_BUDGET: usize = 2048;

/// SEC-P080-MED-001: Scan raw JSON bytes for duplicate object keys at any nesting depth.
///
/// Returns `Some(key)` with the first duplicate key found, `None` if all object keys
/// are unique, or `Some("__budget_exceeded__")` when the key budget is exhausted.
/// Returns `None` on any parse ambiguity (conservative: prefers false negatives
/// over false positives so valid non-P080 requests are never incorrectly rejected).
///
/// This function is called at the raw-byte boundary BEFORE serde_json typed extraction,
/// so duplicate keys that would be silently collapsed by last-value-wins semantics are caught.
pub(crate) fn find_duplicate_json_object_key(s: &str) -> Option<String> {
    struct Scanner<'a> {
        b: &'a [u8],
        p: usize,
        keys_scanned: usize,
    }
    impl<'a> Scanner<'a> {
        fn peek(&self) -> Option<u8> {
            self.b.get(self.p).copied()
        }
        fn advance(&mut self) {
            if self.p < self.b.len() {
                self.p += 1;
            }
        }
        fn skip_ws(&mut self) {
            while matches!(self.peek(), Some(b' ' | b'\t' | b'\n' | b'\r')) {
                self.advance();
            }
        }
        /// SEC-P080-HIGH-002: read a JSON string with canonical Unicode decoding.
        /// `\uXXXX` sequences are decoded to the actual Unicode character (not
        /// replaced with U+FFFD), so `requested_action` and `requested_action`
        /// produce the same key string as serde_json does, closing the escape bypass.
        fn read_string(&mut self) -> Option<String> {
            if self.peek() != Some(b'"') {
                return None;
            }
            self.advance();
            let mut out = String::new();
            loop {
                match self.peek()? {
                    b'"' => {
                        self.advance();
                        return Some(out);
                    }
                    b'\\' => {
                        self.advance();
                        let ch = self.peek()?;
                        match ch {
                            b'"' | b'\\' | b'/' => { out.push(ch as char); self.advance(); }
                            b'n' | b'r' | b't' | b'b' | b'f' => {
                                let mapped = match ch {
                                    b'n' => '\n', b'r' => '\r', b't' => '\t', b'b' => '\x08', _ => '\x0C',
                                };
                                out.push(mapped);
                                self.advance();
                            }
                            b'u' => {
                                self.advance();
                                match self.read_hex4() {
                                    None => out.push('\u{FFFD}'),
                                    Some(cp) if (0xD800..=0xDBFF).contains(&(cp as u32)) => {
                                        // High surrogate — try to consume the paired \uXXXX.
                                        let saved = self.p;
                                        let combined = if self.peek() == Some(b'\\') {
                                            self.advance();
                                            if self.peek() == Some(b'u') {
                                                self.advance();
                                                match self.read_hex4() {
                                                    Some(low) if (0xDC00..=0xDFFF).contains(&(low as u32)) => {
                                                        let full = 0x10000u32
                                                            + ((cp as u32 - 0xD800) << 10)
                                                            + (low as u32 - 0xDC00);
                                                        char::from_u32(full)
                                                    }
                                                    _ => { self.p = saved; None }
                                                }
                                            } else {
                                                self.p = saved;
                                                None
                                            }
                                        } else {
                                            None
                                        };
                                        out.push(combined.unwrap_or('\u{FFFD}'));
                                    }
                                    Some(cp) if (0xDC00..=0xDFFF).contains(&(cp as u32)) => out.push('\u{FFFD}'),
                                    Some(cp) => out.push(char::from_u32(cp as u32).unwrap_or('\u{FFFD}')),
                                }
                            }
                            _ => { self.advance(); out.push('\u{FFFD}'); }
                        }
                    }
                    b => {
                        out.push(b as char);
                        self.advance();
                    }
                }
            }
        }

        /// Consume exactly 4 hex digits and return the decoded u16 value,
        /// or None if any digit is missing or not hexadecimal.
        fn read_hex4(&mut self) -> Option<u16> {
            let mut val: u16 = 0;
            for _ in 0..4 {
                let d: u16 = match self.peek()? {
                    c @ b'0'..=b'9' => (c - b'0') as u16,
                    c @ b'a'..=b'f' => (c - b'a') as u16 + 10,
                    c @ b'A'..=b'F' => (c - b'A') as u16 + 10,
                    _ => return None,
                };
                val = (val << 4) | d;
                self.advance();
            }
            Some(val)
        }
        fn advance_delimiter(&mut self, close: u8) -> bool {
            self.skip_ws();
            match self.peek() {
                Some(b',') => { self.advance(); true }
                Some(b) if b == close => { self.advance(); false }
                _ => false,
            }
        }
        fn scan_value(&mut self) -> Option<String> {
            self.skip_ws();
            match self.peek()? {
                b'{' => { self.advance(); self.scan_object_body() }
                b'[' => { self.advance(); self.scan_array_body() }
                b'"' => { let _ = self.read_string(); None }
                b't' | b'f' | b'n' => {
                    while matches!(self.peek(), Some(b'a'..=b'z')) { self.advance(); }
                    None
                }
                _ => {
                    while !matches!(self.peek(), None | Some(b',' | b'}' | b']' | b' ' | b'\t' | b'\n' | b'\r')) {
                        self.advance();
                    }
                    None
                }
            }
        }
        fn scan_object_body(&mut self) -> Option<String> {
            self.skip_ws();
            if self.peek() == Some(b'}') { self.advance(); return None; }
            let mut seen = std::collections::HashSet::new();
            loop {
                self.skip_ws();
                let key = self.read_string()?;
                self.keys_scanned += 1;
                if self.keys_scanned > SCAN_KEY_BUDGET {
                    // Budget exhausted: stop scanning, return sentinel.
                    return Some("__budget_exceeded__".to_string());
                }
                if !seen.insert(key.clone()) { return Some(key); }
                self.skip_ws();
                if self.peek() == Some(b':') { self.advance(); }
                if let Some(dup) = self.scan_value() { return Some(dup); }
                if !self.advance_delimiter(b'}') { return None; }
            }
        }
        fn scan_array_body(&mut self) -> Option<String> {
            self.skip_ws();
            if self.peek() == Some(b']') { self.advance(); return None; }
            loop {
                if let Some(dup) = self.scan_value() { return Some(dup); }
                if !self.advance_delimiter(b']') { return None; }
            }
        }
    }
    let mut scanner = Scanner {
        b: s.as_bytes(),
        p: 0,
        keys_scanned: 0,
    };
    scanner.scan_value()
}

/// Match the native public submit tool and its advertised compatibility alias.
fn review_storage_submission_execution(
    request: &crate::protocol::JsonRpcRequest,
) -> Option<uuid::Uuid> {
    if request.method != "tools/call" {
        return None;
    }
    let params = request.params.as_ref()?;
    if crate::tools::canonical_tool_name(params.get("name")?.as_str()?)
        != crate::tools::workflow_outputs::submit_spec().name
    {
        return None;
    }
    uuid::Uuid::parse_str(params.pointer("/arguments/agent_execution_id")?.as_str()?).ok()
}

fn json_response(
    status: StatusCode,
    body: &crate::protocol::JsonRpcResponse,
    session_id: Option<&str>,
) -> Response {
    let json = serde_json::to_string(body).unwrap_or_default();

    let mut builder = Response::builder()
        .status(status)
        .header("content-type", "application/json");

    if let Some(sid) = session_id {
        builder = builder.header("mcp-session-id", sid);
    }

    builder
        .body(Body::from(json))
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

#[cfg(test)]
mod tests {
    use super::*;
    use engine::{command_handler::CommandHandler, event_bus, work_queue::WorkQueue};
    use tower::ServiceExt;

    #[test]
    fn review_storage_native_arrival_matches_the_registered_submit_tool() {
        let execution=uuid::Uuid::new_v4();
        let registered=crate::tools::workflow_outputs::submit_spec().name;
        for name in [registered.as_str(), "workflow_outputs_submit"] {
            let request=crate::protocol::JsonRpcRequest{jsonrpc:"2.0".into(),id:Some(serde_json::json!(1)),
                method:"tools/call".into(),params:Some(serde_json::json!({"name":name,"arguments":{"agent_execution_id":execution}}))};
            assert_eq!(review_storage_submission_execution(&request),Some(execution),"arrival missing for {name}");
        }
        let other=crate::protocol::JsonRpcRequest{jsonrpc:"2.0".into(),id:Some(serde_json::json!(1)),
            method:"tools/call".into(),params:Some(serde_json::json!({"name":"runs.get","arguments":{"agent_execution_id":execution}}))};
        assert_eq!(review_storage_submission_execution(&other),None);
    }

    const INIT_REQ: &str = r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#;

    async fn post_json(
        mcp: Arc<McpServer>,
        headers: HeaderMap,
        rid: Option<&str>,
        body: &str,
    ) -> (StatusCode, serde_json::Value) {
        let resp = handle_mcp_post(
            State(mcp),
            headers,
            rid.map(|r| Extension(graphql_server::request_id::RequestId(r.to_string()))),
            body.to_string(),
        )
        .await;
        let status = resp.status();
        (status, response_json(resp).await)
    }

    fn bearer_header(token: &str) -> HeaderMap {
        let mut h = HeaderMap::new();
        h.insert("authorization", format!("Bearer {token}").parse().unwrap());
        h
    }

    fn operator_auth_header() -> HeaderMap {
        bearer_header("test-token-xxxxxxxxxxxxxxxxxxxxx")
    }

    async fn build_server(enforce_policy: bool) -> Arc<McpServer> {
        let pool = crate::pg_fixture::open("").await.unwrap();
        let writer = Arc::new(db::writer::DbWriter::new(pool.clone()));
        db::writer::register_shared_writer(&pool, writer)
            .await
            .unwrap();
        let handler = Arc::new(CommandHandler::new(
            pool.clone(),
            event_bus::new_bus(64),
            WorkQueue::new(pool.clone()),
        ));
        let server = McpServer::new(pool, handler, auth::PrincipalTable::test_fixture());
        Arc::new(if enforce_policy {
            let policy = Arc::new(
                auth::boundary::BoundaryPolicy::from_embedded_with_mode(
                    auth::boundary::PolicyMode::Enforce,
                )
                .expect("embedded fixture"),
            );
            server.with_boundary_policy(policy)
        } else {
            server
        })
    }

    async fn test_server() -> Arc<McpServer> {
        build_server(false).await
    }

    async fn test_server_with_boundary_policy() -> Arc<McpServer> {
        build_server(true).await
    }

    async fn response_json(response: Response) -> serde_json::Value {
        let bytes = axum::body::to_bytes(response.into_body(), 1024 * 1024)
            .await
            .unwrap();
        serde_json::from_slice(&bytes).unwrap()
    }

    async fn post_oversized(auth: Option<&str>) -> StatusCode {
        let mut req = axum::http::Request::builder().method("POST").uri("/mcp");
        if let Some(h) = auth { req = req.header("authorization", h); }
        let req = req.body(Body::from("x".repeat(MCP_HTTP_BODY_LIMIT_BYTES + 1))).unwrap();
        routes(test_server().await).oneshot(req).await.unwrap().status()
    }

    async fn call_tool_code(server: Arc<McpServer>, principal: &auth::Principal, id: i64, name: &str) -> serde_json::Value {
        let req = crate::protocol::JsonRpcRequest {
            jsonrpc: "2.0".to_string(),
            id: Some(serde_json::json!(id)),
            method: "tools/call".to_string(),
            params: Some(serde_json::json!({ "name": name, "arguments": {} })),
        };
        serde_json::to_value(server.handle_request(req, principal).await).unwrap()["error"]["code"].clone()
    }

    #[tokio::test]
    async fn test_mcp_http_rejects_missing_authorization_header() {
        let (status, json) = post_json(test_server().await, HeaderMap::new(), None, INIT_REQ).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(json["error"]["code"], -32000);
        assert_eq!(json["error"]["message"], "unauthorized");
    }

    #[tokio::test]
    async fn test_mcp_http_rejects_unknown_bearer_token() {
        let (status, json) = post_json(test_server().await, bearer_header("bad-token-xxxxxxxxxxxxxxxxxxxxxx"), None, INIT_REQ).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(json["error"]["code"], -32000);
        assert_eq!(json["error"]["message"], "unauthorized");
    }

    #[tokio::test]
    async fn sec_high_001_mcp_http_observes_live_principal_revocation() {
        let mcp = test_server().await;
        let live_source = mcp.live_principal_source();
        live_source.update(auth::PrincipalTable::test_fixture());
        let headers = operator_auth_header();

        let (_, authorized) = post_json(mcp.clone(), headers.clone(), None, INIT_REQ).await;
        assert!(authorized.get("error").is_none());

        live_source.update(auth::PrincipalTable::test_fixture_with_class(
            "observer-token-xxxxxxxxxxxxxxxxxx",
            "test-operator",
            auth::PrincipalClass::Observer,
        ));
        let (_, revoked) = post_json(
            mcp.clone(),
            headers.clone(),
            None,
            r#"{"jsonrpc":"2.0","id":2,"method":"initialize","params":{}}"#,
        )
        .await;
        assert_eq!(revoked["error"]["code"], -32000);
        assert_eq!(revoked["error"]["message"], "unauthorized");

        live_source.update(auth::PrincipalTable::test_fixture_disabled_token(
            "test-token-xxxxxxxxxxxxxxxxxxxxx",
            "test-operator",
        ));
        let (_, disabled) = post_json(
            mcp.clone(),
            headers.clone(),
            None,
            r#"{"jsonrpc":"2.0","id":3,"method":"initialize","params":{}}"#,
        )
        .await;
        assert_eq!(disabled["error"]["code"], -32000);
        assert_eq!(disabled["error"]["message"], "unauthorized");

        live_source.update(auth::PrincipalTable::test_fixture_with_class(
            "test-token-xxxxxxxxxxxxxxxxxxxxx",
            "test-operator",
            auth::PrincipalClass::Observer,
        ));
        let (_, rescoped) = post_json(
            mcp,
            headers,
            None,
            r#"{"jsonrpc":"2.0","id":4,"method":"tools/list","params":{}}"#,
        )
        .await;
        assert!(rescoped.get("error").is_none());
        let tools = rescoped["result"]["tools"].as_array().expect("tools/list");
        assert!(!tools.iter().any(|t| t["name"] == "reports_get"));
    }

    #[tokio::test]
    async fn test_mcp_http_error_includes_request_id_in_error_data() {
        let (status, json) = post_json(
            test_server().await,
            HeaderMap::new(),
            Some("rid-mcp-xyz"),
            INIT_REQ,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(json["error"]["code"], -32000);
        assert_eq!(json["error"]["data"]["request_id"], "rid-mcp-xyz");
    }

    #[tokio::test]
    async fn test_mcp_http_parse_error_includes_request_id() {
        let (_, json) = post_json(
            test_server().await,
            operator_auth_header(),
            Some("rid-parse-1"),
            "not-json",
        )
        .await;
        assert_eq!(json["error"]["code"], -32700);
        assert_eq!(json["error"]["data"]["request_id"], "rid-parse-1");
    }

    #[tokio::test]
    async fn proposal_087_mcp_http_rejects_oversized_unauthenticated_body_before_auth() {
        assert_eq!(post_oversized(None).await, StatusCode::PAYLOAD_TOO_LARGE);
    }

    #[tokio::test]
    async fn proposal_087_mcp_http_rejects_oversized_authenticated_body_before_parse() {
        assert_eq!(post_oversized(Some("Bearer test-token")).await, StatusCode::PAYLOAD_TOO_LARGE);
    }

    #[tokio::test]
    async fn p080_http_rejects_duplicate_keys_before_jsonrpc_last_wins_parse() {
        let (status, json) = post_json(
            test_server().await,
            operator_auth_header(),
            None,
            r#"{"jsonrpc":"2.0","id":80,"method":"tools/call","method":"initialize","params":{"name":"p080.diagnostics.get.v1","arguments":{"schema_version":"p080_diagnostics_get_request_v1","schema_version":"p080_diagnostics_get_request_v1"}}}"#,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(json["result"]["schema_version"], "p080_error_response_v1");
        assert_eq!(json["result"]["code"], "duplicate_key");
        assert_eq!(json["result"]["detail"]["duplicate_key"], "method");
    }

    #[tokio::test]
    async fn p080_http_rejects_duplicate_keys_before_auth_and_with_escaped_method() {
        let (status, json) = post_json(
            test_server().await,
            HeaderMap::new(),
            None,
            r#"{"jsonrpc":"2.0","id":80,"method":"tools\/call","params":{"name":"p080.diagnostics.get.v1","arguments":{"schema_version":"p080_diagnostics_get_request_v1","schema_version":"p080_diagnostics_get_request_v1"}}}"#,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(json["result"]["schema_version"], "p080_error_response_v1");
        assert_eq!(json["result"]["code"], "duplicate_key");
        assert_eq!(json["result"]["detail"]["duplicate_key"], "schema_version");
    }

    #[tokio::test]
    async fn duplicate_key_preflight_rejects_all_tool_calls_not_just_p080() {
        let (status, json) = post_json(
            test_server().await,
            operator_auth_header(),
            None,
            r#"{"jsonrpc":"2.0","id":80,"method":"tools/call","params":{"name":"runtime.health","arguments":{"schema_version":"runtime_health_request_v1","schema_version":"runtime_health_request_v1"}}}"#,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(json["result"]["code"], "duplicate_key");
    }

    #[test]
    fn p080_gate_matches_codex_underscore_alias_names() {
        for tool in [
            "p080_diagnostics_get_v1",
            "p080_reconcile_request_v1",
            "p080_clear_permanent_hold_v1",
        ] {
            assert!(raw_looks_like_p080_tools_call(&format!(
                r#"{{"jsonrpc":"2.0","method":"tools/call","params":{{"name":"{tool}","arguments":{{}}}}}}"#
            )));
        }
        assert!(!raw_looks_like_p080_tools_call(
            r#"{"jsonrpc":"2.0","method":"tools/call","params":{"name":"runtime.health","arguments":{}}}"#
        ));
    }

    #[test]
    fn p080_duplicate_key_scanner_canonicalizes_unicode_escaped_keys() {
        let dup = find_duplicate_json_object_key(
            r#"{"jsonrpc":"2.0","method":"tools/call","params":{"name":"p080.diagnostics.get.v1","arguments":{"requested_action":"diagnose_only","requested\u005faction":"repair_if_safe"}}}"#,
        );
        assert_eq!(dup.as_deref(), Some("requested_action"));
    }

    /// matrix_row: p081.agent_operator.mcp_initialize.capability
    /// required_test: mcp_initialize_boundary_policy_capability
    #[tokio::test]
    async fn p081_mcp_initialize_exposes_boundary_policy_capability() {
        let (status, json) = post_json(
            test_server_with_boundary_policy().await,
            operator_auth_header(),
            None,
            INIT_REQ,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert!(json["error"].is_null());
        let bp = &json["result"]["capabilities"]["boundary_policy"];
        assert!(!bp.is_null());
        assert_eq!(bp["denied_known_tool_code"], -32004);
        assert_eq!(bp["field_casing"], "snake_case");
        assert_eq!(bp["capability_schema_version"], 1);
    }

    #[tokio::test]
    async fn p081_mcp_initialize_default_constructor_exposes_shadow_boundary_capability() {
        let (_, json) =
            post_json(test_server().await, operator_auth_header(), None, INIT_REQ).await;
        assert!(json["error"].is_null());
        let bp = &json["result"]["capabilities"]["boundary_policy"];
        assert_eq!(bp["mode"], "shadow");
        assert_eq!(bp["denied_known_tool_code"], -32004);
    }

    /// matrix_row: p081.agent_operator.mcp_tools_call.command
    /// required_test: denied_out_of_scope_tool
    #[tokio::test]
    async fn p081_known_tool_denied_by_capability_returns_32004() {
        let mut agent = auth::Principal::new("agent-no-caps", auth::PrincipalClass::Agent);
        agent.tool_capabilities.clear();
        assert_eq!(call_tool_code(test_server().await, &agent, 42, "runs.list").await, -32004);
    }

    /// matrix_row: none (unknown tool)
    #[tokio::test]
    async fn p081_unknown_tool_returns_32601_not_32004() {
        let operator = auth::Principal::new("op", auth::PrincipalClass::Operator);
        assert_eq!(call_tool_code(test_server_with_boundary_policy().await, &operator, 99, "nonexistent.tool").await, -32601);
    }
}
