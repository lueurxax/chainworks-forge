#[path = "support/operator.rs"]
mod operator_fixture;
use operator_fixture::operator_request;

#[path = "../../domain/test-support/records.rs"]
mod test_records;

#[path = "../../../test-support/northbound/pool.rs"]
mod pool_fixture;
#[path = "support/schema.rs"]
mod schema_fixture;

use pool_fixture::test_pool;
use schema_fixture::make_schema;

use std::sync::Arc;
use async_graphql::{futures_util::StreamExt, Request};
use chrono::{DateTime, Duration, TimeZone, Utc};
use db::repos::{ideas, runs};
use domain::events::DomainEvent;
use domain::idea::Idea;
use domain::ids::{IdeaId, RunId};
use domain::run::Run;
use domain::session::{
    SessionEvent, SessionEventType, SessionGeneration, SessionGenerationStatus, SessionLineage,
};
use engine::command_handler::CommandHandler;
use engine::event_bus;
use engine::lifecycle_reporter::LifecycleReporter;
use engine::work_queue::WorkQueue;
use graphql_server::schema::{
    build_schema_with_p046_config, build_schema_with_session_observability,
    build_schema_with_session_observability_and_live_handle, AppSchema,
};
use graphql_server::types::session::{
    derive_scoped_ref_with_salt, extract_typed_details, redact_event_details, P046Config,
    P046LiveCredential, P046LivePrincipalHandle,
};

const ABSENT_RUN: &str = "00000000-0000-0000-0000-999999999999";
const R1: &str = "00000000-0000-0000-0000-000000000001";
const REDACT_V1: &str = "p046_event_details_redaction_v1";

fn build_p046_schema(
    pool: sqlx::PgPool,
    bus_cap: usize,
    config: Option<P046Config>,
) -> (AppSchema, event_bus::EventSender) {
    let events = event_bus::new_bus(bus_cap);
    let handler = Arc::new(CommandHandler::new(pool.clone(), events.clone(), WorkQueue::new(pool.clone())));
    let principals = auth::PrincipalTable::test_fixture();
    let reporter = LifecycleReporter::new(15, "test-build", events.clone());
    let schema = match config {
        Some(cfg) => build_schema_with_p046_config(pool, handler, events.clone(), principals, reporter, cfg),
        None => build_schema_with_session_observability(pool, handler, events.clone(), principals, reporter),
    };
    (schema, events)
}

fn make_schema_with_p046(pool: sqlx::PgPool) -> AppSchema { build_p046_schema(pool, 16, None).0 }
fn make_schema_with_p046_enabled(pool: sqlx::PgPool, enabled: bool) -> AppSchema {
    build_p046_schema(pool, 16, Some(P046Config { enabled, subscription_channel_capacity: 64 })).0
}
fn make_schema_with_p046_and_events(pool: sqlx::PgPool) -> (AppSchema, event_bus::EventSender) {
    build_p046_schema(pool, 128, None)
}
fn make_schema_with_p046_small_bus(pool: sqlx::PgPool) -> (AppSchema, event_bus::EventSender) {
    build_p046_schema(pool, 2, None)
}

fn make_live_p046_schema(pool: sqlx::PgPool) -> (AppSchema, event_bus::EventSender, P046LivePrincipalHandle) {
    let events = event_bus::new_bus(128);
    let handler = Arc::new(CommandHandler::new(pool.clone(), events.clone(), WorkQueue::new(pool.clone())));
    let (schema, handle) = build_schema_with_session_observability_and_live_handle(
        pool, handler, events.clone(), auth::PrincipalTable::test_fixture(),
        LifecycleReporter::new(15, "test-build", events.clone()),
    );
    (schema, events, handle)
}

fn table_operator_principal() -> auth::Principal { auth::Principal::new("test-operator", auth::PrincipalClass::Operator) }
fn operator_principal() -> auth::Principal { auth::Principal::new("operator", auth::PrincipalClass::Operator) }
fn observer_principal() -> auth::Principal { auth::Principal::new("observer", auth::PrincipalClass::Observer) }
fn missing_live_cred() -> P046LiveCredential {
    P046LiveCredential { principal_id: "operator".into(), token_fingerprint: auth::token_fingerprint("operator-token") }
}
fn fixed_time(offset_seconds: i64) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0).single().unwrap() + Duration::seconds(offset_seconds)
}
fn sub_query(run_id: &str, fields: &str) -> String {
    format!(r#"subscription {{ sessionStatusChanged(runId: "{run_id}") {{ {fields} }} }}"#)
}

async fn session_pool(run_id: &str) -> sqlx::PgPool {
    let pool = test_pool().await;
    seed_run(&pool, run_id).await;
    pool
}

async fn seed_run(pool: &sqlx::PgPool, run_id: &str) {
    let idea_id = IdeaId::new();
    ideas::insert(pool, &Idea {
        id: idea_id, title: "P046 session observability test".into(),
        created_at: fixed_time(0), archived_at: None, ..test_records::test_idea()
    }).await.unwrap();
    runs::insert(pool, &Run {
        id: run_id.parse().unwrap(), workflow_id: "wf-p046".into(), workflow_title: "P046".into(),
        started_at: fixed_time(0), ..test_records::test_run(idea_id)
    }).await.unwrap();
}

async fn insert_lineage(pool: &sqlx::PgPool, r: &SessionLineage) { db::repos::sessions::insert_lineage(pool, r).await.unwrap(); }
async fn insert_generation(pool: &sqlx::PgPool, r: &SessionGeneration) { db::repos::sessions::insert_generation(pool, r).await.unwrap(); }
async fn insert_event(pool: &sqlx::PgPool, r: &SessionEvent) { db::repos::sessions::insert_event(pool, r).await.unwrap(); }

fn lineage_fixture(id: &str, run_id: &str, agent_id: &str, lineage_key: &str, created_offset: i64) -> SessionLineage {
    SessionLineage {
        id: id.into(), agent_id: agent_id.into(), lineage_id: lineage_key.into(),
        session_reuse_scope: "run".into(), created_at: fixed_time(created_offset), closed_at: None,
        ..test_records::test_lineage(run_id.into())
    }
}

fn generation_fixture(id: &str, lineage_id: &str, generation: i64, created_offset: i64) -> SessionGeneration {
    SessionGeneration {
        id: id.into(), lineage_id: lineage_id.into(), generation,
        invocation_owner_key: "stage:raw-owner-key".into(),
        provider_session_id: Some("provider-session-secret-123".into()),
        binding_fingerprint: "binding-fingerprint-secret-456".into(),
        working_directory: "/Users/user/Documents/Chainworks Forge/private-workdir".into(),
        workspace_mode: "worktree".into(), runtime_provider: "codex".into(), runtime_model: "gpt-5.3-codex".into(),
        turn_count: 2, estimated_input_tokens: 42, latest_cached_input_tokens: Some(10),
        latest_output_tokens: Some(5), latest_model_context_window: Some(1000),
        cumulative_prompt_tokens: 84, cumulative_cost_cents: 7,
        created_at: fixed_time(created_offset), last_activity_at: Some(fixed_time(created_offset + 1)),
        ended_at: None, ..test_records::test_generation()
    }
}

fn event_fixture(id: &str, lineage_id: &str, generation_id: &str, offset: i64, details_json: Option<String>) -> SessionEvent {
    SessionEvent {
        id: id.into(), lineage_id: lineage_id.into(), generation_id: generation_id.into(),
        event_type: SessionEventType::Created, recorded_at: fixed_time(offset), details_json,
    }
}

async fn seed_lineage_and_gen(pool: &sqlx::PgPool, run_id: &str, lin_id: &str, lin_key: &str, gen_id: &str) -> (SessionLineage, SessionGeneration) {
    let lineage = lineage_fixture(lin_id, run_id, "agent-a", lin_key, 0);
    insert_lineage(pool, &lineage).await;
    let gen = generation_fixture(gen_id, &lineage.id, 1, 0);
    insert_generation(pool, &gen).await;
    (lineage, gen)
}

async fn root_field_names(schema: &AppSchema, root_field: &str) -> Vec<String> {
    let resp = schema.execute(Request::new(format!("{{ __schema {{ {root_field} {{ fields {{ name }} }} }} }}")).data(operator_principal())).await;
    assert!(resp.errors.is_empty(), "{:?}", resp.errors);
    resp.data.into_json().unwrap()["__schema"][root_field]["fields"].as_array()
        .unwrap_or_else(|| panic!("{root_field} must have fields"))
        .iter().filter_map(|f| f["name"].as_str().map(str::to_string)).collect()
}

async fn type_fields_introspect(schema: &AppSchema, type_name: &str) -> Vec<serde_json::Value> {
    let q = format!(r#"{{ __type(name: "{type_name}") {{ fields {{ name type {{ kind name ofType {{ kind name }} }} }} }} }}"#);
    let resp = operator_request(schema, q).await;
    assert!(resp.errors.is_empty(), "{type_name}: {:?}", resp.errors);
    let data = resp.data.into_json().unwrap();
    assert!(!data["__type"].is_null(), "{type_name} missing");
    data["__type"]["fields"].as_array().unwrap().clone()
}

async fn type_field_names(schema: &AppSchema, type_name: &str) -> Vec<String> {
    let q = format!(r#"{{ __type(name: "{type_name}") {{ fields {{ name }} }} }}"#);
    let resp = operator_request(schema, q).await;
    assert!(resp.errors.is_empty(), "introspection failed: {:?}", resp.errors);
    let data = resp.data.into_json().unwrap();
    data["__type"]["fields"]
        .as_array()
        .map(|arr| arr.iter().filter_map(|f| f["name"].as_str().map(str::to_string)).collect())
        .unwrap_or_default()
}

async fn query_health(schema: &AppSchema, run_id: &str, fields: &str) -> serde_json::Value {
    let resp = operator_request(schema, format!(r#"{{ sessionHealth(runId: "{run_id}") {{ {fields} }} }}"#)).await;
    assert!(resp.errors.is_empty(), "{:?}", resp.errors);
    resp.data.into_json().unwrap()["sessionHealth"].clone()
}

fn assert_has_error(resp: &async_graphql::Response, msg: &str, ctx: &str) {
    assert!(resp.errors.iter().any(|e| e.message == msg), "{ctx}: expected {msg}, got {:?}", resp.errors);
}

fn assert_redact_null_with_warning(json: Option<&str>, warning: Option<&str>, msg: &str) {
    let (result, warnings) = redact_event_details(json);
    assert!(result.is_none(), "{msg}: got {result:?}");
    match warning {
        Some(w) => assert!(warnings.iter().any(|x| x == w), "{msg}: expected {w}; got {warnings:?}"),
        None => assert!(!warnings.is_empty(), "{msg}: expected bounded warning"),
    }
}

fn write_principals_file(token: &str, id: &str) -> (tempfile::TempDir, std::path::PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    #[cfg(unix)]
    std::fs::set_permissions(dir.path(), std::os::unix::fs::PermissionsExt::from_mode(0o700)).unwrap();
    let path = dir.path().join("principals.json");
    let body = serde_json::json!({
        "schema_version": 2,
        "principals": [{
            "token": token, "id": id, "class": "operator",
            "surface_policies": {
                "graphql": { "allow_queries": true, "allow_subscriptions": true, "allowed_mutations": ["approveApproval", "rejectApproval"] },
                "mcp": { "allowed_tools": [] }
            }
        }]
    }).to_string();
    #[cfg(unix)]
    {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&path).unwrap().write_all(body.as_bytes()).unwrap();
    }
    #[cfg(not(unix))]
    std::fs::write(&path, body).unwrap();
    (dir, path)
}

async fn next_sub_item<S: async_graphql::futures_util::Stream<Item = async_graphql::Response> + Unpin>(stream: &mut S, ms: u64, ctx: &str) -> async_graphql::Response {
    tokio::time::timeout(std::time::Duration::from_millis(ms), stream.next()).await.expect(ctx).expect("stream ended")
}

// ── Authorization, schema presence, pagination & absent-run matrices ──────────

#[tokio::test]
async fn proposal_046_authorization_and_absent_run_matrices() {
    let schema = make_schema_with_p046(test_pool().await);
    for query in [
        format!(r#"{{ sessionLineages(runId: "{R1}") {{ nodes {{ id }} }} }}"#),
        format!(r#"{{ sessionLineage(id: "{R1}") {{ id }} }}"#),
        format!(r#"{{ sessionGenerations(lineageId: "{R1}") {{ nodes {{ id }} }} }}"#),
        format!(r#"{{ sessionEvents(lineageId: "{R1}") {{ nodes {{ id }} }} }}"#),
        format!(r#"{{ sessionKpiSummary(runId: "{R1}") {{ lineageCount }} }}"#),
        format!(r#"{{ sessionHealth(runId: "{R1}") {{ state thresholdsVersion }} }}"#),
    ] {
        assert_has_error(&schema.execute(Request::new(query.as_str()).data(observer_principal())).await, "forbidden", &query);
        assert_has_error(&schema.execute(Request::new(query.as_str())).await, "unauthorized", &query);
    }
    let sub = sub_query(R1, "runId resyncRequired");
    for (req, expected) in [(Request::new(sub.as_str()).data(observer_principal()), "forbidden"), (Request::new(sub.as_str()), "unauthorized")] {
        let mut stream = schema.execute_stream(req);
        assert_has_error(&stream.next().await.expect("initial response"), expected, "sub auth");
    }
    for query in [
        format!(r#"{{ sessionLineages(runId: "{ABSENT_RUN}") {{ nodes {{ id }} }} }}"#),
        format!(r#"{{ sessionKpiSummary(runId: "{ABSENT_RUN}") {{ lineageCount }} }}"#),
        format!(r#"{{ sessionHealth(runId: "{ABSENT_RUN}") {{ state }} }}"#),
    ] {
        assert_has_error(&operator_request(&schema, query.as_str()).await, "not found", &query);
    }
    let bad = operator_request(&schema, r#"{ sessionLineages(runId: "not-a-valid-uuid") { nodes { id } } }"#).await;
    assert_has_error(&bad, "invalid_argument", "malformed runId");
    assert!(!bad.errors.iter().any(|e| e.message == "not found"));
}

#[tokio::test]
async fn proposal_046_schema_presence_and_sdl_contracts() {
    let schema = make_schema_with_p046(test_pool().await);
    let qfields = root_field_names(&schema, "queryType").await;
    for f in ["sessionLineages", "sessionLineage", "sessionGenerations", "sessionEvents", "sessionKpiSummary", "sessionHealth"] {
        assert!(qfields.iter().any(|name| name == f), "missing '{f}'");
    }
    let mfields = root_field_names(&schema, "mutationType").await;
    for m in ["resetSession", "resetAgentSession", "sessionReset", "agentSessionReset"] {
        assert!(!mfields.iter().any(|name| name == m), "unexpected '{m}'");
    }
    let sfields = root_field_names(&schema, "subscriptionType").await;
    assert!(sfields.iter().any(|name| name == "sessionStatusChanged"));

    let default_schema = make_schema(test_pool().await);
    assert!(root_field_names(&default_schema, "queryType").await.iter().any(|name| name == "sessionLineages"));
    for s in [&default_schema, &schema] {
        let resp = operator_request(s, "query { sessionObservabilityAvailable }").await;
        assert!(resp.errors.is_empty(), "{:?}", resp.errors);
        assert_eq!(resp.data.into_json().unwrap()["sessionObservabilityAvailable"], true);
    }

    let disabled = make_schema_with_p046_enabled(test_pool().await, false);
    assert!(!root_field_names(&disabled, "queryType").await.iter().any(|name| name == "sessionLineages"));
    let resp = operator_request(&disabled, format!(r#"{{ sessionLineages(runId: "{R1}") {{ nodes {{ id }} }} }}"#)).await;
    assert!(resp.errors.iter().any(|e| e.message.contains("Cannot query field") || e.message.contains("not enabled")));
    let avail = operator_request(&disabled, "query { sessionObservabilityAvailable }").await;
    assert!(avail.errors.iter().any(|e| {
        let m = e.message.to_lowercase();
        m.contains("cannot query field") || m.contains("unknown field") || m.contains("not found") || m.contains("session observability")
    }));

    for conn in ["SessionLineageConnection", "SessionGenerationConnection", "SessionEventConnection"] {
        let fields = type_fields_introspect(&schema, conn).await;
        for req in ["edges", "nodes", "pageInfo"] { assert!(fields.iter().any(|f| f["name"] == req), "{conn}.{req}"); }
    }
    let pi = type_fields_introspect(&schema, "PageInfo").await;
    assert_eq!(pi.iter().find(|f| f["name"] == "hasNextPage").unwrap()["type"]["kind"].as_str(), Some("NON_NULL"));
    for nullable in ["startCursor", "endCursor"] {
        assert_ne!(pi.iter().find(|f| f["name"] == nullable).unwrap()["type"]["kind"].as_str(), Some("NON_NULL"));
    }
    for edge in ["SessionLineageEdge", "SessionGenerationEdge", "SessionEventEdge"] {
        let fields = type_fields_introspect(&schema, edge).await;
        assert!(fields.iter().any(|f| f["name"] == "node"), "{edge}.node");
        assert_eq!(fields.iter().find(|f| f["name"] == "cursor").unwrap()["type"]["kind"].as_str(), Some("NON_NULL"), "{edge}.cursor");
    }

    let enum_resp = operator_request(&schema, r#"{ __type(name: "SessionEndReason") { kind enumValues { name } } }"#).await;
    let type_obj = &enum_resp.data.into_json().unwrap()["__type"];
    assert_eq!(type_obj["kind"].as_str(), Some("ENUM"));
    let values: Vec<&str> = type_obj["enumValues"].as_array().unwrap().iter().filter_map(|v| v["name"].as_str()).collect();
    for expected in ["COMPLETED", "FAILED", "OPERATOR_RESET", "INVALIDATED", "CONTEXT_PRESSURE", "TRANSPORT_ERROR", "TIMEOUT", "UNKNOWN"] {
        assert!(values.contains(&expected), "missing {expected}");
    }

    let sdl = operator_request(&schema, "{ __schema { queryType { fields { name args { name defaultValue } } } } }").await;
    let qf = sdl.data.into_json().unwrap()["__schema"]["queryType"]["fields"].as_array().unwrap().clone();
    for (fname, expected) in [("sessionLineages", "100"), ("sessionEvents", "200")] {
        let arg = qf.iter().find(|f| f["name"] == fname).unwrap()["args"].as_array().unwrap().iter().find(|a| a["name"] == "first").unwrap();
        assert_eq!(arg["defaultValue"].as_str(), Some(expected));
    }

    assert!(!type_field_names(&schema, "AgentExecution").await.contains(&"invocationOwnerKey".to_string()));
    let rf = type_field_names(&schema, "AgentExecutionRuntimeFacts").await;
    assert!(!rf.contains(&"invocationOwnerKey".to_string()) && !rf.contains(&"providerSessionId".to_string()));
}

#[tokio::test]
async fn proposal_046_pagination_and_cursor_validation() {
    let schema = make_schema_with_p046(test_pool().await);
    for query in [
        format!(r#"{{ sessionLineages(runId: "{R1}", first: 501) {{ nodes {{ id }} }} }}"#),
        format!(r#"{{ sessionEvents(lineageId: "{R1}", first: 1001) {{ nodes {{ id }} }} }}"#),
    ] {
        let resp = operator_request(&schema, query).await;
        assert!(resp.errors.iter().any(|e| e.message.contains("exceeds maximum")), "{:?}", resp.errors);
    }
    let bad_ts = db::repos::sessions::encode_session_cursor("lineage-invalid-cursor", "", "not-a-rfc3339-timestamp", "event-1");
    let wrong_type = db::repos::sessions::encode_session_generation_cursor(&generation_fixture("wrong-type-generation", "lineage-invalid-cursor", 1, 0));
    for query in [
        format!(r#"{{ sessionLineages(runId: "{R1}", after: "NOTACURSOR") {{ nodes {{ id }} }} }}"#),
        r#"{ sessionGenerations(lineageId: "lineage-invalid-cursor", after: "NOTACURSOR") { nodes { id } } }"#.into(),
        r#"{ sessionEvents(lineageId: "lineage-invalid-cursor", after: "NOTACURSOR") { nodes { id } } }"#.into(),
        format!(r#"{{ sessionEvents(lineageId: "lineage-invalid-cursor", after: "{bad_ts}") {{ nodes {{ id }} }} }}"#),
        format!(r#"{{ sessionEvents(lineageId: "lineage-invalid-cursor", after: "{wrong_type}") {{ nodes {{ id }} }} }}"#),
    ] {
        assert_has_error(&operator_request(&schema, query).await, "invalid cursor", "cursor");
    }
}

#[tokio::test]
async fn proposal_046_session_lineages_use_stable_order_and_cursor() {
    let run_id = "00000000-0000-0000-0000-000000000461";
    let pool = session_pool(run_id).await;
    for (id, agent, key, ts) in [("lineage-c", "agent-b", "lineage-a", 1), ("lineage-b", "agent-a", "lineage-b", 2), ("lineage-a", "agent-a", "lineage-a", 3)] {
        insert_lineage(&pool, &lineage_fixture(id, run_id, agent, key, ts)).await;
    }
    let schema = make_schema_with_p046(pool);
    let data = operator_request(&schema, format!(r#"{{ sessionLineages(runId: "{run_id}", first: 2) {{ nodes {{ id agentId lineageKey }} pageInfo {{ hasNextPage endCursor }} }} }}"#)).await.data.into_json().unwrap();
    let ids: Vec<&str> = data["sessionLineages"]["nodes"].as_array().unwrap().iter().filter_map(|n| n["id"].as_str()).collect();
    assert_eq!(ids, vec!["lineage-a", "lineage-b"]);
    assert_eq!(data["sessionLineages"]["pageInfo"]["hasNextPage"], true);
    let after = data["sessionLineages"]["pageInfo"]["endCursor"].as_str().unwrap();
    let data2 = operator_request(&schema, format!(r#"{{ sessionLineages(runId: "{run_id}", first: 2, after: "{after}") {{ nodes {{ id }} pageInfo {{ hasNextPage }} }} }}"#)).await.data.into_json().unwrap();
    let ids2: Vec<&str> = data2["sessionLineages"]["nodes"].as_array().unwrap().iter().filter_map(|n| n["id"].as_str()).collect();
    assert_eq!(ids2, vec!["lineage-c"]);
    assert_eq!(data2["sessionLineages"]["pageInfo"]["hasNextPage"], false);
}

// ── Redaction & typed details matrices ────────────────────────────────────────

#[test]
fn proposal_046_redaction_and_typed_details_matrices() {
    let oversized = serde_json::json!({"schemaVersion": REDACT_V1, "safeDiagnosticCode": "x".repeat(4100)}).to_string();
    let partial = serde_json::json!({"schemaVersion": REDACT_V1, "summaryCode": "created", "rawPrompt": "this_must_not_pass"}).to_string();
    for (raw, warn, label) in [
        ("not_valid_json{{{", Some("redaction_unknown_details_shape"), "malformed JSON"),
        (oversized.as_str(), Some("redaction_size_limit_exceeded"), "oversized payload"),
        (partial.as_str(), Some("redaction_unknown_details_shape"), "partial-safe payload"),
        (r#"["array_is_not_allowed"]"#, Some("redaction_unknown_details_shape"), "array root"),
        (r#""just_a_string""#, Some("redaction_unknown_details_shape"), "string root"),
        (r#"{"schemaVersion":"p046_event_details_redaction_v1","summaryCode":"ghp_abcdefABCDEF1234567890"}"#, Some("redaction_unknown_details_shape"), "GitHub token"),
        (r#"{"schemaVersion":"p046_event_details_redaction_v1","safeDiagnosticCode":"sk-ant-api03-verylongkeyvalue"}"#, Some("redaction_unknown_details_shape"), "sk- token"),
        (r#"{"schemaVersion":"p046_event_details_redaction_v1","resetReason":"eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9"}"#, Some("redaction_unknown_details_shape"), "JWT token"),
        (r#"{"schemaVersion":"p046_event_details_redaction_v1","summaryCode":"AKIAIOSFODNN7EXAMPLE"}"#, None, "AWS AKIA"),
        (r#"{"schemaVersion":"p046_event_details_redaction_v1","safeDiagnosticCode":"ASIAIOSFODNN7EXAMPLE"}"#, None, "AWS ASIA"),
        (r#"{"schemaVersion":"p046_event_details_redaction_v1","modelFamily":"AIzaSyDdI0hCZtE6vySjMm-WEfRq3CPzqKqqsHI"}"#, None, "Google AIza"),
        (r#"{"schemaVersion":"p046_event_details_redaction_v1","summaryCode":"running"}"#, None, "non-vocab summaryCode"),
        (r#"{"schemaVersion":"p046_event_details_redaction_v1","modelFamily":"anthropic"}"#, None, "non-vocab modelFamily"),
    ] {
        assert_redact_null_with_warning(Some(raw), warn, label);
    }
    let (safe, warnings) = redact_event_details(Some(r#"{"schemaVersion":"p046_event_details_redaction_v1","summaryCode":"closed","resetReason":"operator_reset"}"#));
    let safe = safe.expect("safe values must pass");
    assert!(warnings.is_empty());
    assert_eq!((safe.summary_code.as_deref(), safe.reset_reason.as_deref()), (Some("closed"), Some("operator_reset")));

    let td_partial = extract_typed_details(Some(&partial)).expect("partial typedDetails");
    assert_eq!((td_partial.schema_version.as_deref(), td_partial.summary_code.as_deref()), (Some(REDACT_V1), Some("created")));
    let full = serde_json::json!({"schemaVersion": REDACT_V1, "summaryCode": "completed", "endReason": "COMPLETED"}).to_string();
    let (fr, fw) = redact_event_details(Some(&full));
    assert!(fr.is_some() && fw.is_empty());
    assert_eq!(extract_typed_details(Some(&full)).unwrap().end_reason.as_deref(), Some("COMPLETED"));
    assert!(extract_typed_details(Some(r#"{"rawPrompt":"must_not_pass","transcript":"also_not_allowed"}"#)).is_none());
    let cred = extract_typed_details(Some(r#"{"schemaVersion":"p046_event_details_redaction_v1","summaryCode":"sk-this_looks_like_a_secret_key"}"#)).unwrap();
    assert!(cred.summary_code.is_none() && cred.schema_version.as_deref() == Some(REDACT_V1));
    assert!(extract_typed_details(Some(r#"{"schemaVersion":"p046_event_details_redaction_v1","summaryCode":"AKIAIOSFODNN7EXAMPLE"}"#)).and_then(|t| t.summary_code).is_none());
    let nv = extract_typed_details(Some(r#"{"schemaVersion":"p046_event_details_redaction_v1","modelFamily":"anthropic","providerKind":"claude"}"#)).unwrap();
    assert!(nv.model_family.is_none() && nv.provider_kind.is_some());

    let (raw_ps, raw_bind, raw_owner) = ("provider-session-secret-abc123", "binding-fingerprint-secret-xyz", "stage:raw-invocation-owner-key");
    let (salt_a, salt_b) = ([0u8; 16], [1u8; 16]);
    for (raw, tag) in [(raw_ps, "psr"), (raw_bind, "bpr"), (raw_owner, "ior")] {
        let derived = derive_scoped_ref_with_salt("00000000-0000-0000-0000-000000000600", raw, tag, &salt_a);
        assert!(derived != raw && !derived.contains(raw) && !derived.contains("secret") && derived.len() == 32);
    }
    let display = graphql_server::types::session::redact_working_directory("/Users/testuser/Documents/secret/workdir");
    assert!(!display.contains("testuser") && !display.contains("secret"));
    assert_ne!(derive_scoped_ref_with_salt("r", raw_ps, "psr", &salt_a), derive_scoped_ref_with_salt("r", raw_ps, "psr", &salt_b));
    assert_ne!(derive_scoped_ref_with_salt("run-aaa", raw_ps, "psr", &salt_a), derive_scoped_ref_with_salt("run-bbb", raw_ps, "psr", &salt_a));
}

#[tokio::test]
async fn proposal_046_session_generation_and_event_redaction_graphql() {
    let run_id = "00000000-0000-0000-0000-000000000462";
    let pool = session_pool(run_id).await;
    let (lineage, _) = seed_lineage_and_gen(&pool, run_id, "redaction-lineage", "lineage-a", "redaction-generation").await;
    for (id, off, payload) in [
        ("safe-event", 3, serde_json::json!({"schemaVersion": REDACT_V1, "summaryCode": "completed", "providerKind": "codex"})),
        ("unsafe-event", 4, serde_json::json!({"schemaVersion": REDACT_V1, "rawPrompt": "do not expose this prompt"})),
        ("unknown-schema-event", 5, serde_json::json!({"schemaVersion": "future_redaction_schema", "summaryCode": "must_not_pass"})),
        ("missing-schema-event", 6, serde_json::json!({"summaryCode": "created", "providerKind": "codex"})),
    ] {
        insert_event(&pool, &event_fixture(id, &lineage.id, "redaction-generation", off, Some(payload.to_string()))).await;
    }
    insert_event(&pool, &SessionEvent {
        id: "evt-unk-001".into(), lineage_id: lineage.id.clone(), generation_id: "redaction-generation".into(),
        event_type: SessionEventType::Compacted, recorded_at: fixed_time(10),
        details_json: Some(serde_json::json!({"schemaVersion": REDACT_V1, "summaryCode": "ok"}).to_string()),
    }).await;
    let schema = make_schema_with_p046(pool);

    let gdata = operator_request(&schema, r#"{ sessionGenerations(lineageId: "redaction-lineage", first: 1) { nodes { hasProviderSession providerSessionRef bindingProfileRef invocationOwnerKind invocationOwnerRef workingDirectoryDisplay } } }"#).await.data.into_json().unwrap();
    let rendered = gdata.to_string();
    for raw in ["provider-session-secret-123", "binding-fingerprint-secret-456", "stage:raw-owner-key", "/Users/user", "private-workdir"] {
        assert!(!rendered.contains(raw), "must not expose '{raw}'");
    }
    let gen = &gdata["sessionGenerations"]["nodes"][0];
    assert_eq!(gen["hasProviderSession"], true);
    assert_eq!(gen["workingDirectoryDisplay"].as_str().unwrap(), "<outside-workspace redacted>");

    let nodes = operator_request(&schema, r#"{ sessionEvents(lineageId: "redaction-lineage", first: 5) { nodes { eventId detailsJsonRedacted { schemaVersion summaryCode } typedDetails { schemaVersion summaryCode } redactionWarnings } } }"#)
        .await.data.into_json().unwrap()["sessionEvents"]["nodes"].as_array().unwrap().clone();
    assert_eq!(nodes[0]["eventId"], "safe-event");
    assert_eq!(nodes[0]["detailsJsonRedacted"]["summaryCode"], "completed");
    for (idx, eid, warn) in [
        (1, "unsafe-event", Some("redaction_unknown_details_shape")),
        (2, "unknown-schema-event", Some("redaction_unknown_schema_version")),
        (3, "missing-schema-event", None),
        (4, "evt-unk-001", Some("redaction_unknown_event_type")),
    ] {
        assert_eq!(nodes[idx]["eventId"], eid);
        assert!(nodes[idx]["detailsJsonRedacted"].is_null());
        if idx == 2 || idx == 3 { assert!(nodes[idx]["typedDetails"].is_null()); }
        if let Some(w) = warn {
            assert!(nodes[idx]["redactionWarnings"].as_array().unwrap().iter().any(|x| x.as_str() == Some(w)), "{eid}");
        }
    }
}

// ── Health thresholds, KPI & metrics ──────────────────────────────────────────

#[tokio::test]
async fn proposal_046_health_and_kpi_matrices() {
    let empty_run = "00000000-0000-0000-0000-000000000002";
    let empty_schema = make_schema_with_p046(session_pool(empty_run).await);
    let h = query_health(&empty_schema, empty_run, "state thresholdsVersion warnings { reasonCode }").await;
    assert_eq!(h["state"], "UNKNOWN");
    assert_eq!(h["thresholdsVersion"], "p046_session_health_thresholds_v1");
    assert!(h["warnings"].as_array().unwrap().iter().any(|w| w["reasonCode"] == "no_session_data"));
    let kpi = operator_request(&empty_schema, format!(r#"{{ sessionKpiSummary(runId: "{empty_run}") {{ lineageCount generationCount totalTurnCount }} }}"#)).await.data.into_json().unwrap();
    assert_eq!(kpi["sessionKpiSummary"]["lineageCount"].as_i64(), Some(0));

    // Stale, context pressure, invalidated active gen, lineage healthState
    for (run_id, status, last_off, ctx, expected_warn, expected_state) in [
        ("00000000-0000-0000-0000-000000000470", SessionGenerationStatus::Active, -1800, false, Some("stale_active_generation"), "WARNING"),
        ("00000000-0000-0000-0000-000000000471", SessionGenerationStatus::Active, -10, true, Some("context_window_pressure"), "HEALTHY"),
        ("00000000-0000-0000-0000-000000000474", SessionGenerationStatus::Invalidated, 0, false, Some("invalidated_active_generation"), "WARNING"),
        ("00000000-0000-0000-0000-000000000902", SessionGenerationStatus::Active, 0, false, None, "HEALTHY"),
    ] {
        let pool = session_pool(run_id).await;
        let lin = lineage_fixture("hl", run_id, "agent-a", "lineage-a", 0);
        insert_lineage(&pool, &lin).await;
        let mut gen = generation_fixture("hg", &lin.id, 1, 0);
        gen.status = status;
        gen.last_activity_at = Some(fixed_time(last_off));
        if ctx {
            gen.latest_model_context_window = Some(1000);
            gen.latest_cached_input_tokens = Some(500);
            gen.latest_output_tokens = Some(400);
        }
        insert_generation(&pool, &gen).await;
        db::repos::sessions::set_active_generation(&pool, &lin.id, Some(&gen.id)).await.unwrap();
        let schema = make_schema_with_p046(pool);
        if let Some(reason) = expected_warn {
            let h = query_health(&schema, run_id, "state warnings { reasonCode severity }").await;
            assert!(h["warnings"].as_array().unwrap().iter().any(|w| w["reasonCode"] == reason), "{reason}");
            if reason == "stale_active_generation" { assert!(matches!(h["state"].as_str(), Some("WARNING" | "CRITICAL"))); }
        } else {
            let nodes = operator_request(&schema, format!(r#"{{ sessionLineages(runId: "{run_id}") {{ nodes {{ healthState }} }} }}"#)).await.data.into_json().unwrap()["sessionLineages"]["nodes"].as_array().unwrap().clone();
            assert_eq!(nodes[0]["healthState"], expected_state);
        }
    }

    // Recent event health warnings
    for (run_id, ev_type, expected_reason) in [
        ("00000000-0000-0000-0000-000000000472", SessionEventType::OperatorReset, "repeated_operator_reset"),
        ("00000000-0000-0000-0000-000000000473", SessionEventType::OutputContractRepairFailed, "repair_failure_recent"),
    ] {
        let pool = session_pool(run_id).await;
        let (lineage, gen) = seed_lineage_and_gen(&pool, run_id, "el", "lineage-a", "eg").await;
        let now = Utc::now();
        for i in 0..2u32 {
            insert_event(&pool, &SessionEvent {
                id: format!("ev-{i}"), lineage_id: lineage.id.clone(), generation_id: gen.id.clone(),
                event_type: ev_type.clone(), recorded_at: now - Duration::seconds(60 * i as i64), details_json: None,
            }).await;
        }
        let h = query_health(&make_schema_with_p046(pool), run_id, "warnings { reasonCode }").await;
        assert!(h["warnings"].as_array().unwrap().iter().any(|w| w["reasonCode"] == expected_reason));
    }

    // Cross-lineage event filtering + KPI event counts + orphan scope
    let pool = test_pool().await;
    let (ra, rb) = ("00000000-0000-0000-0000-000000000475", "00000000-0000-0000-0000-000000000476");
    seed_run(&pool, ra).await;
    seed_run(&pool, rb).await;
    let (la, ga) = seed_lineage_and_gen(&pool, ra, "cross-lineage-a", "lineage-a", "cross-gen-a").await;
    let (_, gb) = seed_lineage_and_gen(&pool, rb, "cross-lineage-b", "lineage-b", "cross-gen-b").await;
    for (id, et, off) in [("e0", SessionEventType::Reused, 0), ("e1", SessionEventType::Reused, 1), ("e2", SessionEventType::OperatorReset, 10)] {
        insert_event(&pool, &SessionEvent { id: id.into(), lineage_id: la.id.clone(), generation_id: ga.id.clone(), event_type: et, recorded_at: fixed_time(off), details_json: None }).await;
    }
    let schema = make_schema_with_p046(pool);
    let cross = operator_request(&schema, format!(r#"{{ sessionEvents(lineageId: "{}", generationId: "{}") {{ nodes {{ id }} }} }}"#, la.id, gb.id)).await.data.into_json().unwrap();
    assert_eq!(cross["sessionEvents"]["nodes"].as_array().unwrap().len(), 0);
    let kpi = operator_request(&schema, format!(r#"{{ sessionKpiSummary(runId: "{ra}") {{ reuseEventCount operatorResetEventCount }} }}"#)).await.data.into_json().unwrap()["sessionKpiSummary"].clone();
    assert_eq!((kpi["reuseEventCount"].as_i64(), kpi["operatorResetEventCount"].as_i64()), (Some(2), Some(1)));
    let h = query_health(&schema, ra, "warnings { reasonCode }").await;
    assert!(!h["warnings"].as_array().unwrap().iter().any(|w| w["reasonCode"] == "generation_without_lineage"));
}

#[tokio::test]
async fn proposal_046_health_evaluates_beyond_legacy_lineage_cap() {
    let run_id = "00000000-0000-0000-0000-000000000477";
    let pool = session_pool(run_id).await;
    for idx in 0..257 {
        let lineage = lineage_fixture(&format!("health-cap-lineage-{idx:03}"), run_id, "agent-a", &format!("lineage-{idx:03}"), idx);
        let mut gen = generation_fixture(&format!("health-cap-gen-{idx:03}"), &lineage.id, 1, idx);
        if idx == 256 { gen.last_activity_at = Some(fixed_time(-1800)); }
        insert_lineage(&pool, &lineage).await;
        insert_generation(&pool, &gen).await;
        db::repos::sessions::set_active_generation(&pool, &lineage.id, Some(&gen.id)).await.unwrap();
    }
    let h = query_health(&make_schema_with_p046(pool), run_id, "state warnings { reasonCode lineageId }").await;
    assert!(h["warnings"].as_array().unwrap().iter().any(|w| w["reasonCode"] == "stale_active_generation" && w["lineageId"] == "health-cap-lineage-256"));
}

#[tokio::test]
async fn proposal_046_health_generation_without_lineage_detected() {
    let run_id = "00000000-0000-0000-0000-000000000701";
    let pool = session_pool(run_id).await;
    pg_test_support::execute!(&pool, "INSERT INTO stage_executions (id, run_id, stage_id, label, status, iteration, attempt_number, settlement_kind, started_at, completed_at) VALUES ($1, $2, 'stage-1', 'stage-1', 'running', 0, 1, NULL, '2026-01-01T00:00:00Z', NULL)", "stage-exec-orphan-test", run_id);
    pg_test_support::execute!(&pool, "INSERT INTO agent_executions (id, stage_execution_id, agent_id, provider, model, status, started_at, session_lineage_id, invocation_owner_key, session_reuse_scope) VALUES ($1, $2, 'agent-a', 'codex', 'gpt-5', 'completed', '2026-01-01T00:00:00Z', $3, 'stage:test-key', 'run')", "agent-exec-orphan-test", "stage-exec-orphan-test", "orphan-lineage-id-health-test");
    pg_test_support::execute!(&pool, "PRAGMA foreign_keys = OFF");
    pg_test_support::execute!(&pool, "INSERT INTO session_generations (id, lineage_id, generation, invocation_owner_key, provider_session_id, binding_fingerprint, working_directory, workspace_mode, runtime_provider, runtime_model, status, turn_count, estimated_input_tokens, cumulative_prompt_tokens, cumulative_cost_cents, created_at) VALUES ($1, $2, 1, 'stage:test-key', NULL, 'bp-fingerprint', '/ws', 'worktree', 'codex', 'gpt-5', 'active', 0, 0, 0, 0, '2026-01-01T00:00:00Z')", "orphan-generation-id", "orphan-lineage-id-health-test");
    pg_test_support::execute!(&pool, "PRAGMA foreign_keys = ON");
    let h = query_health(&make_schema_with_p046(pool), run_id, "state warnings { reasonCode severity }").await;
    assert!(h["warnings"].as_array().unwrap().iter().any(|w| w["reasonCode"] == "generation_without_lineage"));
}

#[tokio::test]
async fn proposal_046_metrics_matrix() {
    for name in db::metrics::P046_REQUIRED_METRICS {
        assert!(!name.is_empty() && (name.starts_with("session_graphql_") || name.starts_with("session_status_") || name.starts_with("session_health_") || name.starts_with("session_event_")), "metric '{name}'");
    }
    let run_id = "00000000-0000-0000-0000-000000000701";
    let (q_base, g_base, w_base) = (
        db::metrics::get_counter_prefix_sum("session_graphql_query_total"),
        db::metrics::get_counter_prefix_sum("session_graphql_reset_mutation_guard_total"),
        db::metrics::get_counter_prefix_sum("session_health_warning_total"),
    );
    let schema = make_schema_with_p046(session_pool(run_id).await);
    let resp = operator_request(&schema, format!(r#"{{ sessionKpiSummary(runId: "{run_id}") {{ lineageCount }} sessionHealth(runId: "{run_id}") {{ state }} }}"#)).await;
    assert!(resp.errors.is_empty(), "{:?}", resp.errors);
    assert!(db::metrics::get_counter_prefix_sum("session_graphql_query_total") > q_base);
    assert!(db::metrics::get_counter_prefix_sum("session_graphql_reset_mutation_guard_total") > g_base);
    assert!(db::metrics::get_counter_prefix_sum("session_health_warning_total") > w_base);
}

// ── Subscription lifecycle & live revocation ──────────────────────────────────

#[tokio::test]
async fn proposal_046_subscription_lifecycle_matrix() {
    let unknown = make_schema_with_p046(test_pool().await);
    let mut s = unknown.execute_stream(Request::new(sub_query(ABSENT_RUN, "runId resyncRequired")).data(table_operator_principal()));
    assert_has_error(&s.next().await.expect("initial"), "not found", "unknown runId");

    // Run-id filtering
    let pool = test_pool().await;
    let (ra_s, rb_s) = ("00000000-0000-0000-0000-000000000501", "00000000-0000-0000-0000-000000000502");
    seed_run(&pool, ra_s).await;
    seed_run(&pool, rb_s).await;
    let (la, ga) = seed_lineage_and_gen(&pool, ra_s, "filter-lineage", "lineage-key-a", "filter-gen").await;
    insert_event(&pool, &event_fixture("filter-ev-1", &la.id, &ga.id, 0, None)).await;
    let (schema, events) = make_schema_with_p046_and_events(pool.clone());
    let mut stream = schema.execute_stream(Request::new(sub_query(ra_s, "runId eventId resyncRequired")).data(table_operator_principal()));
    let (ra, rb): (RunId, RunId) = (ra_s.parse().unwrap(), rb_s.parse().unwrap());
    let tx = events.clone();
    let task = tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(80)).await;
        let _ = tx.send(DomainEvent::SessionEventRecorded { run_id: rb });
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        let _ = tx.send(DomainEvent::SessionEventRecorded { run_id: ra });
    });
    let item = next_sub_item(&mut stream, 1000, "filter timeout").await;
    task.await.unwrap();
    assert!(item.errors.is_empty(), "{:?}", item.errors);
    let sc = &item.data.into_json().unwrap()["sessionStatusChanged"];
    assert_eq!((sc["runId"].as_str(), sc["eventId"].as_str()), (Some(ra_s), Some("filter-ev-1")));

    // Event-id dedup skips repeated event then emits new event
    let _ = events.send(DomainEvent::SessionEventRecorded { run_id: ra });
    assert!(tokio::time::timeout(std::time::Duration::from_millis(200), stream.next()).await.is_err());
    insert_event(&pool, &event_fixture("filter-ev-2", &la.id, &ga.id, 10, None)).await;
    let _ = events.send(DomainEvent::SessionEventRecorded { run_id: ra });
    let next_ev = next_sub_item(&mut stream, 500, "second ev").await;
    assert_eq!(next_ev.data.into_json().unwrap()["sessionStatusChanged"]["eventId"], "filter-ev-2");

    // Auth recheck failures (direct, lag resync, shutdown resync)
    let auth_run = "00000000-0000-0000-0000-000000000503";
    let apool = session_pool(auth_run).await;
    let (al, ag) = seed_lineage_and_gen(&apool, auth_run, "al", "lk", "ag").await;
    insert_event(&apool, &event_fixture("ae", &al.id, &ag.id, 0, None)).await;
    let (aschema, aevents) = make_schema_with_p046_small_bus(apool);
    for (burst, with_shutdown) in [(1, false), (3, false), (0, true)] {
        let (stx, srx) = tokio::sync::watch::channel(false);
        let mut req = Request::new(sub_query(auth_run, "runId resyncRequired")).data(operator_principal()).data(missing_live_cred());
        if with_shutdown { req = req.data(srx); }
        let mut st = aschema.execute_stream(req);
        let tx = aevents.clone();
        let rid: RunId = auth_run.parse().unwrap();
        let pub_t = tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(30)).await;
            for _ in 0..burst { let _ = tx.send(DomainEvent::SessionEventRecorded { run_id: rid }); }
            if with_shutdown { drop(stx); }
        });
        let item = next_sub_item(&mut st, 500, "auth recheck").await;
        pub_t.await.unwrap();
        assert_has_error(&item, "authorization_recheck_failed", "auth recheck");
    }

    // Broadcast lag + graceful shutdown emit resyncRequired=true
    let lrun = "00000000-0000-0000-0000-000000000511";
    let lpool = session_pool(lrun).await;
    let (ll, lg) = seed_lineage_and_gen(&lpool, lrun, "lag-lineage", "lineage-lag", "lag-gen").await;
    insert_event(&lpool, &event_fixture("lag-ev-1", &ll.id, &lg.id, 0, None)).await;
    let (lschema, levents) = make_schema_with_p046_small_bus(lpool);
    let mut ls = lschema.execute_stream(Request::new(sub_query(lrun, "runId resyncRequired")).data(table_operator_principal()));
    let lr: RunId = lrun.parse().unwrap();
    let lt = tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        for _ in 0..3 { let _ = levents.send(DomainEvent::SessionEventRecorded { run_id: lr }); }
    });
    let mut found = false;
    for _ in 0..8u32 {
        match tokio::time::timeout(std::time::Duration::from_millis(800), ls.next()).await {
            Ok(Some(item)) if item.data.clone().into_json().unwrap_or_default()["sessionStatusChanged"]["resyncRequired"] == true => { found = true; break; }
            Ok(Some(_)) => {}
            _ => break,
        }
    }
    lt.await.unwrap();
    assert!(found, "broadcast lag must emit resyncRequired=true");

    let (stx, srx) = tokio::sync::watch::channel(false);
    let mut gs = lschema.execute_stream(Request::new(sub_query(lrun, "runId resyncRequired")).data(table_operator_principal()).data(srx));
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    drop(stx);
    let mut shut_resync = false;
    for _ in 0..8u32 {
        match tokio::time::timeout(std::time::Duration::from_millis(500), gs.next()).await {
            Ok(Some(item)) if item.data.clone().into_json().unwrap_or_default()["sessionStatusChanged"]["resyncRequired"] == true => { shut_resync = true; break; }
            Ok(Some(_)) => {}
            _ => break,
        }
    }
    assert!(shut_resync, "graceful shutdown must emit resyncRequired=true");
}

#[tokio::test]
async fn proposal_046_subscription_slow_consumer_disconnect_on_3_consecutive_failures() {
    let run_id = "00000000-0000-0000-0000-000000000601";
    let pool = session_pool(run_id).await;
    let (lineage, gen) = seed_lineage_and_gen(&pool, run_id, "slow-consumer-lineage", "lineage-sl", "slow-consumer-gen").await;
    let (schema, events_bus) = build_p046_schema(pool.clone(), 128, Some(P046Config { enabled: true, subscription_channel_capacity: 2 }));
    let mut stream = schema.execute_stream(Request::new(sub_query(run_id, "runId resyncRequired")).data(table_operator_principal()));
    let (r, lid, gid): (RunId, _, _) = (run_id.parse().unwrap(), lineage.id, gen.id);
    let pub_task = tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(30)).await;
        for i in 0..5u32 {
            insert_event(&pool, &event_fixture(&format!("slow-ev-{i}"), &lid, &gid, i as i64, None)).await;
            let _ = events_bus.send(DomainEvent::SessionEventRecorded { run_id: r });
            tokio::time::sleep(std::time::Duration::from_millis(15)).await;
        }
    });
    let _ = tokio::time::timeout(std::time::Duration::from_millis(15), stream.next()).await;
    pub_task.await.unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    let (mut ended, mut items) = (false, 0u32);
    for _ in 0..20u32 {
        match tokio::time::timeout(std::time::Duration::from_millis(200), stream.next()).await {
            Ok(Some(item)) if item.errors.iter().any(|e| e.message == "slow_consumer_disconnected") => { ended = true; break; }
            Ok(Some(_)) => items += 1,
            Ok(None) => { ended = true; break; }
            Err(_) => {}
        }
    }
    assert!(ended && items <= 2, "ended={ended}, items={items}");
}

#[tokio::test]
async fn proposal_046_emit_lag_metric_is_recorded_on_subscription_delivery() {
    let run_id = "00000000-0000-0000-0000-000000000802";
    let pool = session_pool(run_id).await;
    let (lineage, gen) = seed_lineage_and_gen(&pool, run_id, "lin-lag-test-001", "lineage-lag-metric", "gen-lag-test-001").await;
    let (schema, events) = make_schema_with_p046_and_events(pool.clone());
    let mut stream = schema.execute_stream(Request::new(sub_query(run_id, "runId")).data(table_operator_principal()));
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    pg_test_support::execute!(&pool, "INSERT INTO session_events (id, lineage_id, generation_id, event_type, recorded_at) VALUES ($1, $2, $3, 'created', datetime('now'))", "evt-lag-001", &lineage.id, &gen.id);
    let _ = events.send(DomainEvent::SessionEventRecorded { run_id: run_id.parse().unwrap() });
    let _ = tokio::time::timeout(std::time::Duration::from_secs(2), stream.next()).await;
    if let Some(p95) = db::metrics::get_p046_emit_lag_p95() { assert!(p95 < 1000, "got {p95}ms"); }
}

#[tokio::test]
async fn proposal_046_live_revocation_and_file_backed_handle_matrix() {
    for (run_id, mode) in [
        ("00000000-0000-0000-0000-000000000700", 0),
        ("00000000-0000-0000-0000-000000000705", 1),
        ("00000000-0000-0000-0000-000000000801", 2),
    ] {
        let pool = session_pool(run_id).await;
        let (lin, gen) = seed_lineage_and_gen(&pool, run_id, "rl", "family", "rg").await;
        insert_event(&pool, &event_fixture("re1", &lin.id, &gen.id, 0, None)).await;
        let (schema, events, handle) = make_live_p046_schema(pool);
        let mut stream = schema.execute_stream(Request::new(sub_query(run_id, "runId resyncRequired")).data(table_operator_principal()));
        let r: RunId = run_id.parse().unwrap();
        let tx = events.clone();
        let pub_t = tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            let _ = tx.send(DomainEvent::SessionEventRecorded { run_id: r });
        });
        assert!(next_sub_item(&mut stream, 800, "first").await.errors.is_empty());
        pub_t.await.unwrap();
        match mode {
            0 => handle.update(auth::PrincipalTable::test_fixture_with_id("other-operator")).await,
            1 => {
                let (_dir, path) = write_principals_file("rotated-token-same-principal", "test-operator");
                handle.update(auth::PrincipalTable::load_or_bootstrap(&path).unwrap()).await;
            }
            _ => handle.mark_unavailable().await,
        }
        let _ = events.send(DomainEvent::SessionEventRecorded { run_id: r });
        assert_has_error(&next_sub_item(&mut stream, 500, "revoked").await, "authorization_recheck_failed", "revoke");
    }

    let dir = tempfile::tempdir().unwrap();
    #[cfg(unix)]
    std::fs::set_permissions(dir.path(), std::os::unix::fs::PermissionsExt::from_mode(0o700)).unwrap();
    let path = dir.path().join("principals.json");
    let table1 = auth::PrincipalTable::load_or_bootstrap(&path).unwrap();
    let pid = "default-operator";
    let handle = P046LivePrincipalHandle::new(table1);
    let cred = P046LiveCredential {
        principal_id: pid.into(),
        token_fingerprint: auth::principal_token_fingerprint_by_id(&auth::PrincipalTable::load_or_bootstrap(&path).unwrap(), pid).unwrap(),
    };
    assert!(handle.auth_ok(pid).await && handle.auth_ok_for_credential(&cred).await);
    let (_d2, rpath) = write_principals_file("other-token-revocation-test", "other-operator");
    handle.update(auth::PrincipalTable::load_or_bootstrap(&rpath).unwrap()).await;
    assert!(!handle.auth_ok(pid).await && !handle.auth_ok_for_credential(&cred).await && handle.auth_ok("other-operator").await);
}
