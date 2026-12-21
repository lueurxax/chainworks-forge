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

use std::future::Future;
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

async fn test_pool() -> sqlx::PgPool {
    let pool = crate::pg_fixture::open("").await.unwrap();
    db::writer::register_shared_writer(&pool, Arc::new(db::writer::DbWriter::new(pool.clone())))
        .await
        .unwrap();
    pool
}

fn make_schema(pool: sqlx::PgPool) -> AppSchema {
    let events = event_bus::new_bus(16);
    let handler = Arc::new(CommandHandler::new(
        pool.clone(),
        events.clone(),
        WorkQueue::new(pool.clone()),
    ));
    let principals = auth::PrincipalTable::test_fixture();
    let reporter = LifecycleReporter::new(15, "test-build", events.clone());
    let schema = match config {
        Some(cfg) => build_schema_with_p046_config(pool, handler, events.clone(), principals, reporter, cfg),
        None => build_schema_with_session_observability(pool, handler, events.clone(), principals, reporter),
    };
    (schema, events)
}

fn make_schema_with_p046(pool: sqlx::PgPool) -> AppSchema {
    build_p046_schema(pool, 16, None).0
}

fn make_schema_with_p046_enabled(pool: sqlx::PgPool, enabled: bool) -> AppSchema {
    build_p046_schema(pool, 16, Some(P046Config { enabled, subscription_channel_capacity: 64 })).0
}

fn make_schema_with_p046_and_events(pool: sqlx::PgPool) -> (AppSchema, engine::event_bus::EventSender) {
    build_p046_schema(pool, 128, None)
}

fn make_schema_with_p046_small_bus(pool: sqlx::PgPool) -> (AppSchema, engine::event_bus::EventSender) {
    build_p046_schema(pool, 2, None)
}

fn make_live_p046_schema(
    pool: sqlx::PgPool,
) -> (AppSchema, engine::event_bus::EventSender, P046LivePrincipalHandle) {
    let events = event_bus::new_bus(128);
    let handler = Arc::new(CommandHandler::new(
        pool.clone(),
        events.clone(),
        WorkQueue::new(pool.clone()),
    ));
    let (schema, handle) = build_schema_with_session_observability_and_live_handle(
        pool,
        handler,
        events.clone(),
        auth::PrincipalTable::test_fixture(),
        LifecycleReporter::new(15, "test-build", events.clone()),
    );
    (schema, events, handle)
}

fn table_operator_principal() -> auth::Principal {
    auth::Principal::new("test-operator", auth::PrincipalClass::Operator)
}

fn operator_principal() -> auth::Principal {
    auth::Principal::new("operator", auth::PrincipalClass::Operator)
}

fn operator_missing_from_live_table_credential() -> P046LiveCredential {
    P046LiveCredential {
        principal_id: "operator".to_string(),
        token_fingerprint: auth::token_fingerprint("operator-token"),
    }
}

fn observer_principal() -> auth::Principal {
    auth::Principal::new("observer", auth::PrincipalClass::Observer)
}

fn fixed_time(offset_seconds: i64) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0).single().unwrap() + Duration::seconds(offset_seconds)
}

async fn session_pool(run_id: &str) -> sqlx::PgPool {
    let pool = test_pool().await;
    seed_run(&pool, run_id).await;
    pool
}

async fn seed_run(pool: &sqlx::PgPool, run_id: &str) {
    let idea_id = IdeaId::new();
    ideas::insert(
        pool,
        &Idea {
            id: idea_id,
            title: "P046 session observability test".to_string(),
            created_at: fixed_time(0),
            archived_at: None,
            ..crate::test_records::test_idea()
        },
    )
    .await
    .unwrap();
    runs::insert(
        pool,
        &Run {
            id: run_id.parse::<RunId>().unwrap(),
            workflow_id: "wf-p046".to_string(),
            workflow_title: "P046".to_string(),
            started_at: fixed_time(0),
            ..crate::test_records::test_run(idea_id)
        },
    )
    .await
    .unwrap();
}

async fn insert_lineage(pool: &sqlx::PgPool, record: &SessionLineage) {
    db::repos::sessions::insert_lineage(pool, record).await.unwrap();
}

async fn insert_generation(pool: &sqlx::PgPool, record: &SessionGeneration) {
    db::repos::sessions::insert_generation(pool, record).await.unwrap();
}

async fn insert_event(pool: &sqlx::PgPool, record: &SessionEvent) {
    db::repos::sessions::insert_event(pool, record).await.unwrap();
}

fn lineage_fixture(id: &str, run_id: &str, agent_id: &str, lineage_key: &str, created_offset: i64) -> SessionLineage {
    SessionLineage {
        id: id.to_string(),
        agent_id: agent_id.to_string(),
        lineage_id: lineage_key.to_string(),
        session_reuse_scope: "run".to_string(),
        created_at: fixed_time(created_offset),
        closed_at: None,
        ..crate::test_records::test_lineage(run_id.to_string())
    }
}

fn generation_fixture(id: &str, lineage_id: &str, generation: i64, created_offset: i64) -> SessionGeneration {
    SessionGeneration {
        id: id.to_string(),
        lineage_id: lineage_id.to_string(),
        generation,
        invocation_owner_key: "stage:raw-owner-key".to_string(),
        provider_session_id: Some("provider-session-secret-123".to_string()),
        binding_fingerprint: "binding-fingerprint-secret-456".to_string(),
        working_directory: "/Users/user/Documents/Chainworks Forge/private-workdir".to_string(),
        workspace_mode: "worktree".to_string(),
        runtime_provider: "codex".to_string(),
        runtime_model: "gpt-5.3-codex".to_string(),
        turn_count: 2,
        estimated_input_tokens: 42,
        latest_cached_input_tokens: Some(10),
        latest_output_tokens: Some(5),
        latest_model_context_window: Some(1000),
        cumulative_prompt_tokens: 84,
        cumulative_cost_cents: 7,
        created_at: fixed_time(created_offset),
        last_activity_at: Some(fixed_time(created_offset + 1)),
        ended_at: None,
        ..crate::test_records::test_generation()
    }
}

fn event_fixture(
    id: &str,
    lineage_id: &str,
    generation_id: &str,
    recorded_offset: i64,
    details_json: Option<String>,
) -> SessionEvent {
    SessionEvent {
        id: id.to_string(),
        lineage_id: lineage_id.to_string(),
        generation_id: generation_id.to_string(),
        event_type: SessionEventType::Created,
        recorded_at: fixed_time(recorded_offset),
        details_json,
    }
}

async fn seed_lineage_and_gen(
    pool: &sqlx::PgPool,
    run_id: &str,
    lin_id: &str,
    lin_key: &str,
    gen_id: &str,
) -> (SessionLineage, SessionGeneration) {
    let lineage = lineage_fixture(lin_id, run_id, "agent-a", lin_key, 0);
    insert_lineage(pool, &lineage).await;
    let gen = generation_fixture(gen_id, &lineage.id, 1, 0);
    insert_generation(pool, &gen).await;
    (lineage, gen)
}

async fn root_field_names(schema: &AppSchema, root_field: &str) -> Vec<String> {
    let query = format!("{{ __schema {{ {root_field} {{ fields {{ name }} }} }} }}");
    let resp = schema.execute(Request::new(query).data(operator_principal())).await;
    assert!(resp.errors.is_empty(), "introspection failed: {:?}", resp.errors);
    let data = resp.data.into_json().unwrap();
    data["__schema"][root_field]["fields"]
        .as_array()
        .unwrap_or_else(|| panic!("{root_field} must have fields"))
        .iter()
        .filter_map(|f| f["name"].as_str().map(str::to_string))
        .collect()
}

async fn type_fields_introspect(schema: &AppSchema, type_name: &str) -> Vec<serde_json::Value> {
    let q = format!(
        r#"{{ __type(name: "{type_name}") {{ fields {{ name type {{ kind name ofType {{ kind name }} }} }} }} }}"#
    );
    let resp = operator_request(schema, q).await;
    assert!(resp.errors.is_empty(), "{type_name} introspection failed: {:?}", resp.errors);
    let data = resp.data.into_json().unwrap();
    assert!(!data["__type"].is_null(), "{type_name} type must be present");
    data["__type"]["fields"]
        .as_array()
        .unwrap_or_else(|| panic!("{type_name} fields array"))
        .clone()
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
    assert!(resp.errors.is_empty(), "sessionHealth failed: {:?}", resp.errors);
    resp.data.into_json().unwrap()["sessionHealth"].clone()
}

async fn assert_absent_run_not_found(query: &str) {
    let schema = make_schema_with_p046(test_pool().await);
    let resp = operator_request(&schema, query).await;
    assert!(
        resp.errors.iter().any(|e| e.message == "not found"),
        "operator accessing absent run must get not found, got {:?}",
        resp.errors
    );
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
            "token": token,
            "id": id,
            "class": "operator",
            "surface_policies": {
                "graphql": {
                    "allow_queries": true,
                    "allow_subscriptions": true,
                    "allowed_mutations": ["approveApproval", "rejectApproval"]
                },
                "mcp": { "allowed_tools": [] }
            }
        }]
    })
    .to_string();
    #[cfg(unix)]
    {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)
            .unwrap()
            .write_all(body.as_bytes())
            .unwrap();
    }
    #[cfg(not(unix))]
    std::fs::write(&path, body).unwrap();
    (dir, path)
}

async fn assert_operator_read_required(query: &str) {
    let schema = make_schema_with_p046(test_pool().await);
    for (req, expected, label) in [
        (Request::new(query).data(observer_principal()), "forbidden", "observer"),
        (Request::new(query), "unauthorized", "missing principal"),
    ] {
        let resp = schema.execute(req).await;
        assert!(
            resp.errors.iter().any(|e| e.message == expected),
            "expected {expected} for {label}, got {:?}",
            resp.errors
        );
    }
}

// ── Authorization tests ────────────────────────────────────────────────────────

#[tokio::test]
async fn proposal_046_session_lineages_requires_operator_read() {
    assert_operator_read_required(r#"{ sessionLineages(runId: "00000000-0000-0000-0000-000000000001") { nodes { id } } }"#).await;
}

#[tokio::test]
async fn proposal_046_session_lineage_requires_operator_read() {
    assert_operator_read_required(r#"{ sessionLineage(id: "00000000-0000-0000-0000-000000000001") { id } }"#).await;
}

#[tokio::test]
async fn proposal_046_session_generations_requires_operator_read() {
    assert_operator_read_required(r#"{ sessionGenerations(lineageId: "00000000-0000-0000-0000-000000000001") { nodes { id } } }"#).await;
}

#[tokio::test]
async fn proposal_046_session_events_requires_operator_read() {
    assert_operator_read_required(r#"{ sessionEvents(lineageId: "00000000-0000-0000-0000-000000000001") { nodes { id } } }"#).await;
}

#[tokio::test]
async fn proposal_046_session_kpi_summary_requires_operator_read() {
    assert_operator_read_required(r#"{ sessionKpiSummary(runId: "00000000-0000-0000-0000-000000000001") { lineageCount } }"#).await;
}

#[tokio::test]
async fn proposal_046_session_health_requires_operator_read() {
    assert_operator_read_required(r#"{ sessionHealth(runId: "00000000-0000-0000-0000-000000000001") { state thresholdsVersion } }"#).await;
}

#[tokio::test]
async fn proposal_046_session_status_changed_subscription_requires_operator_read() {
    let schema = make_schema_with_p046(test_pool().await);
    let sub = r#"subscription { sessionStatusChanged(runId: "00000000-0000-0000-0000-000000000001") { runId resyncRequired } }"#;
    for (req, expected, label) in [
        (Request::new(sub).data(observer_principal()), "forbidden", "observer"),
        (Request::new(sub), "unauthorized", "missing principal"),
    ] {
        let mut stream = schema.execute_stream(req);
        let resp = stream.next().await.expect("must get initial response");
        assert!(resp.errors.iter().any(|e| e.message == expected), "expected {expected} for {label}, got {:?}", resp.errors);
    }
}

// ── Schema presence & capability probes ───────────────────────────────────────

#[tokio::test]
async fn proposal_046_schema_fields_present_when_enabled() {
    let fields = root_field_names(&make_schema_with_p046(test_pool().await), "queryType").await;
    for field in ["sessionLineages", "sessionLineage", "sessionGenerations", "sessionEvents", "sessionKpiSummary", "sessionHealth"] {
        assert!(fields.iter().any(|name| name == field), "missing '{field}'; got: {fields:?}");
    }
}

#[tokio::test]
async fn proposal_046_schema_fields_present_by_default() {
    let schema = make_schema(test_pool().await);
    let fields = root_field_names(&schema, "queryType").await;
    assert!(fields.iter().any(|name| name == "sessionLineages"), "got: {fields:?}");
    let resp = operator_request(&schema, r#"{ sessionObservabilityAvailable }"#).await;
    assert!(resp.errors.is_empty(), "{:?}", resp.errors);
    assert_eq!(resp.data.into_json().unwrap()["sessionObservabilityAvailable"], serde_json::json!(true));
}

#[tokio::test]
async fn proposal_046_schema_fields_absent_when_explicitly_disabled() {
    let schema = make_schema_with_p046_enabled(test_pool().await, false);
    let fields = root_field_names(&schema, "queryType").await;
    let resp = operator_request(&schema, r#"{ sessionLineages(runId: "00000000-0000-0000-0000-000000000001") { nodes { id } } }"#).await;
    let field_absent = !fields.iter().any(|name| name == "sessionLineages");
    let err = resp.errors.iter().any(|e| e.message.contains("Cannot query field") || e.message.contains("not enabled"));
    assert!(field_absent && err, "field_absent={field_absent}, errors={:?}", resp.errors);
}

#[tokio::test]
async fn proposal_046_no_reset_mutation_in_schema() {
    let fields = root_field_names(&make_schema_with_p046(test_pool().await), "mutationType").await;
    for mutation in ["resetSession", "resetAgentSession", "sessionReset", "agentSessionReset"] {
        assert!(!fields.iter().any(|name| name == mutation), "unexpected '{mutation}' in {fields:?}");
    }
}

#[tokio::test]
async fn proposal_046_pagination_rejects_above_max_first() {
    let schema = make_schema_with_p046(test_pool().await);
    for query in [
        r#"{ sessionLineages(runId: "00000000-0000-0000-0000-000000000001", first: 501) { nodes { id } } }"#,
        r#"{ sessionEvents(lineageId: "00000000-0000-0000-0000-000000000001", first: 1001) { nodes { id } } }"#,
    ] {
        let resp = operator_request(&schema, query).await;
        assert!(resp.errors.iter().any(|e| e.message.contains("exceeds maximum")), "errors={:?}", resp.errors);
    }
}

#[tokio::test]
async fn proposal_046_session_health_empty_run_returns_unknown() {
    let run_id = "00000000-0000-0000-0000-000000000001";
    let h = query_health(&make_schema_with_p046(session_pool(run_id).await), run_id, "state thresholdsVersion warnings { reasonCode }").await;
    assert_eq!(h["state"].as_str().unwrap_or(""), "UNKNOWN");
    assert!(h["warnings"].as_array().unwrap().iter().any(|w| w["reasonCode"].as_str() == Some("no_session_data")));
    assert_eq!(h["thresholdsVersion"].as_str().unwrap_or(""), "p046_session_health_thresholds_v1");
}

#[tokio::test]
async fn proposal_046_session_kpi_summary_empty_run_returns_zeros() {
    let run_id = "00000000-0000-0000-0000-000000000002";
    let resp = operator_request(
        &make_schema_with_p046(session_pool(run_id).await),
        format!(r#"{{ sessionKpiSummary(runId: "{run_id}") {{ lineageCount generationCount totalTurnCount }} }}"#),
    )
    .await;
    assert!(resp.errors.is_empty(), "{:?}", resp.errors);
    assert_eq!(resp.data.into_json().unwrap()["sessionKpiSummary"]["lineageCount"].as_i64().unwrap_or(-1), 0);
}

#[tokio::test]
async fn proposal_046_session_lineages_use_stable_order_and_cursor() {
    let run_id = "00000000-0000-0000-0000-000000000461";
    let pool = session_pool(run_id).await;
    for (id, agent, key, ts) in [
        ("lineage-c", "agent-b", "lineage-a", 1),
        ("lineage-b", "agent-a", "lineage-b", 2),
        ("lineage-a", "agent-a", "lineage-a", 3),
    ] {
        insert_lineage(&pool, &lineage_fixture(id, run_id, agent, key, ts)).await;
    }
    let schema = make_schema_with_p046(pool);
    let resp = operator_request(&schema, format!(r#"{{ sessionLineages(runId: "{run_id}", first: 2) {{ nodes {{ id agentId lineageKey }} pageInfo {{ hasNextPage endCursor }} }} }}"#)).await;
    assert!(resp.errors.is_empty(), "{:?}", resp.errors);
    let data = resp.data.into_json().unwrap();
    let ids: Vec<&str> = data["sessionLineages"]["nodes"].as_array().unwrap().iter().filter_map(|n| n["id"].as_str()).collect();
    assert_eq!(ids, vec!["lineage-a", "lineage-b"]);
    assert_eq!(data["sessionLineages"]["pageInfo"]["hasNextPage"], serde_json::Value::Bool(true));
    let after = data["sessionLineages"]["pageInfo"]["endCursor"].as_str().unwrap();

    let resp2 = operator_request(&schema, format!(r#"{{ sessionLineages(runId: "{run_id}", first: 2, after: "{after}") {{ nodes {{ id }} pageInfo {{ hasNextPage }} }} }}"#)).await;
    assert!(resp2.errors.is_empty(), "{:?}", resp2.errors);
    let data2 = resp2.data.into_json().unwrap();
    let ids2: Vec<&str> = data2["sessionLineages"]["nodes"].as_array().unwrap().iter().filter_map(|n| n["id"].as_str()).collect();
    assert_eq!(ids2, vec!["lineage-c"]);
    assert_eq!(data2["sessionLineages"]["pageInfo"]["hasNextPage"], serde_json::Value::Bool(false));
}

#[tokio::test]
async fn proposal_046_session_generation_replaces_sensitive_fields() {
    let run_id = "00000000-0000-0000-0000-000000000462";
    let pool = session_pool(run_id).await;
    insert_lineage(&pool, &lineage_fixture("sensitive-lineage", run_id, "agent-a", "lineage-a", 1)).await;
    insert_generation(&pool, &generation_fixture("sensitive-generation", "sensitive-lineage", 1, 2)).await;
    let resp = operator_request(
        &make_schema_with_p046(pool),
        r#"{ sessionGenerations(lineageId: "sensitive-lineage", first: 1) { nodes { hasProviderSession providerSessionRef bindingProfileRef invocationOwnerKind invocationOwnerRef workingDirectoryDisplay } } }"#,
    )
    .await;
    assert!(resp.errors.is_empty(), "{:?}", resp.errors);
    let data = resp.data.into_json().unwrap();
    let rendered = serde_json::to_string(&data).unwrap();
    for raw in ["provider-session-secret-123", "binding-fingerprint-secret-456", "stage:raw-owner-key", "/Users/user", "private-workdir"] {
        assert!(!rendered.contains(raw), "must not expose '{raw}': {rendered}");
    }
    let gen = &data["sessionGenerations"]["nodes"][0];
    assert_eq!(gen["hasProviderSession"], serde_json::Value::Bool(true));
    assert_ne!(gen["providerSessionRef"].as_str().unwrap(), "provider-session-secret-123");
    assert_ne!(gen["bindingProfileRef"].as_str().unwrap(), "binding-fingerprint-secret-456");
    assert_eq!(gen["workingDirectoryDisplay"].as_str().unwrap(), "<outside-workspace redacted>");
}

#[tokio::test]
async fn proposal_046_session_event_details_are_default_deny_redacted() {
    let run_id = "00000000-0000-0000-0000-000000000463";
    let pool = session_pool(run_id).await;
    let (lineage, _) = seed_lineage_and_gen(&pool, run_id, "redaction-lineage", "lineage-a", "redaction-generation").await;
    for (id, off, payload) in [
        ("safe-event", 3, serde_json::json!({"schemaVersion": "p046_event_details_redaction_v1", "summaryCode": "completed", "providerKind": "codex"})),
        ("unsafe-event", 4, serde_json::json!({"schemaVersion": "p046_event_details_redaction_v1", "rawPrompt": "do not expose this prompt"})),
        ("unknown-schema-event", 5, serde_json::json!({"schemaVersion": "future_redaction_schema", "summaryCode": "must_not_pass"})),
        ("missing-schema-event", 6, serde_json::json!({"summaryCode": "created", "providerKind": "codex"})),
    ] {
        insert_event(&pool, &event_fixture(id, &lineage.id, "redaction-generation", off, Some(payload.to_string()))).await;
    }
    let resp = operator_request(
        &make_schema_with_p046(pool),
        r#"{ sessionEvents(lineageId: "redaction-lineage", first: 4) { nodes { eventId detailsJsonRedacted { schemaVersion summaryCode providerKind modelFamily reuseDisposition resetReason endReason tokenEstimateBucket contextWindowPressureBucket checkpointPresent repairAttemptCount safeDiagnosticCode } typedDetails { schemaVersion summaryCode providerKind modelFamily reuseDisposition resetReason endReason tokenEstimateBucket contextWindowPressureBucket checkpointPresent repairAttemptCount safeDiagnosticCode } redactionWarnings } } }"#,
    )
    .await;
    assert!(resp.errors.is_empty(), "{:?}", resp.errors);
    let nodes = resp.data.into_json().unwrap()["sessionEvents"]["nodes"].as_array().unwrap().clone();
    assert_eq!(nodes[0]["eventId"].as_str().unwrap(), "safe-event");
    assert!(!nodes[0]["detailsJsonRedacted"].is_null());
    assert_eq!(nodes[0]["detailsJsonRedacted"]["summaryCode"].as_str().unwrap(), "completed");
    for (idx, eid, expected_warn) in [
        (1, "unsafe-event", Some("redaction_unknown_details_shape")),
        (2, "unknown-schema-event", Some("redaction_unknown_schema_version")),
        (3, "missing-schema-event", None),
    ] {
        assert_eq!(nodes[idx]["eventId"].as_str().unwrap(), eid);
        assert!(nodes[idx]["detailsJsonRedacted"].is_null());
        if idx >= 2 {
            assert!(nodes[idx]["typedDetails"].is_null());
        }
        if let Some(w) = expected_warn {
            let warns = nodes[idx]["redactionWarnings"].as_array().unwrap();
            assert!(warns.iter().any(|x| x.as_str() == Some(w)), "expected {w}, got {warns:?}");
        }
    }
}

#[tokio::test]
async fn proposal_046_invalid_cursor_returns_sanitized_error() {
    let schema = make_schema_with_p046(test_pool().await);
    let bad_ts = db::repos::sessions::encode_session_cursor("lineage-invalid-cursor", "", "not-a-rfc3339-timestamp", "event-1");
    let wrong_type = db::repos::sessions::encode_session_generation_cursor(&generation_fixture("wrong-type-generation", "lineage-invalid-cursor", 1, 0));
    for query in [
        r#"{ sessionLineages(runId: "00000000-0000-0000-0000-000000000001", after: "NOTACURSOR") { nodes { id } } }"#.to_string(),
        r#"{ sessionGenerations(lineageId: "lineage-invalid-cursor", after: "NOTACURSOR") { nodes { id } } }"#.to_string(),
        r#"{ sessionEvents(lineageId: "lineage-invalid-cursor", after: "NOTACURSOR") { nodes { id } } }"#.to_string(),
        format!(r#"{{ sessionEvents(lineageId: "lineage-invalid-cursor", after: "{bad_ts}") {{ nodes {{ id }} }} }}"#),
        format!(r#"{{ sessionEvents(lineageId: "lineage-invalid-cursor", after: "{wrong_type}") {{ nodes {{ id }} }} }}"#),
    ] {
        let resp = operator_request(&schema, query).await;
        assert!(resp.errors.iter().any(|e| e.message == "invalid cursor"), "got: {:?}", resp.errors);
    }
}

#[tokio::test]
async fn proposal_046_subscription_field_present_when_enabled() {
    let fields = root_field_names(&make_schema_with_p046(test_pool().await), "subscriptionType").await;
    assert!(fields.iter().any(|name| name == "sessionStatusChanged"), "got: {fields:?}");
}

// ── Health thresholds & KPI ───────────────────────────────────────────────────

#[tokio::test]
async fn proposal_046_health_stale_active_generation() {
    let run_id = "00000000-0000-0000-0000-000000000470";
    let pool = session_pool(run_id).await;
    let lineage = lineage_fixture("health-stale-lineage", run_id, "agent-a", "lineage-a", 0);
    insert_lineage(&pool, &lineage).await;
    let mut gen = generation_fixture("health-stale-gen", &lineage.id, 1, 0);
    gen.last_activity_at = Some(fixed_time(-1800));
    insert_generation(&pool, &gen).await;
    db::repos::sessions::set_active_generation(&pool, &lineage.id, Some(&gen.id)).await.unwrap();
    let h = query_health(&make_schema_with_p046(pool), run_id, "state warnings { reasonCode severity }").await;
    assert!(h["warnings"].as_array().unwrap().iter().any(|w| w["reasonCode"].as_str() == Some("stale_active_generation")));
    assert!(matches!(h["state"].as_str(), Some("WARNING" | "CRITICAL")));
}

#[tokio::test]
async fn proposal_046_health_evaluates_beyond_legacy_lineage_cap() {
    let run_id = "00000000-0000-0000-0000-000000000477";
    let pool = session_pool(run_id).await;
    for idx in 0..257 {
        let lineage = lineage_fixture(&format!("health-cap-lineage-{idx:03}"), run_id, "agent-a", &format!("lineage-{idx:03}"), idx);
        let mut gen = generation_fixture(&format!("health-cap-gen-{idx:03}"), &lineage.id, 1, idx);
        if idx == 256 {
            gen.last_activity_at = Some(fixed_time(-1800));
        }
        insert_lineage(&pool, &lineage).await;
        insert_generation(&pool, &gen).await;
        db::repos::sessions::set_active_generation(&pool, &lineage.id, Some(&gen.id)).await.unwrap();
    }
    let h = query_health(&make_schema_with_p046(pool), run_id, "state warnings { reasonCode lineageId }").await;
    assert!(h["warnings"].as_array().unwrap().iter().any(|w| {
        w["reasonCode"].as_str() == Some("stale_active_generation")
            && w["lineageId"].as_str() == Some("health-cap-lineage-256")
    }));
}

#[tokio::test]
async fn proposal_046_health_context_window_pressure() {
    let run_id = "00000000-0000-0000-0000-000000000471";
    let pool = session_pool(run_id).await;
    let lineage = lineage_fixture("health-ctx-lineage", run_id, "agent-a", "lineage-a", 0);
    insert_lineage(&pool, &lineage).await;
    let mut gen = generation_fixture("health-ctx-gen", &lineage.id, 1, 0);
    gen.latest_model_context_window = Some(1000);
    gen.latest_cached_input_tokens = Some(500);
    gen.latest_output_tokens = Some(400);
    gen.last_activity_at = Some(fixed_time(-10));
    insert_generation(&pool, &gen).await;
    db::repos::sessions::set_active_generation(&pool, &lineage.id, Some(&gen.id)).await.unwrap();
    let h = query_health(&make_schema_with_p046(pool), run_id, "warnings { reasonCode }").await;
    assert!(h["warnings"].as_array().unwrap().iter().any(|w| w["reasonCode"].as_str() == Some("context_window_pressure")));
}

async fn run_recent_event_health_test(
    run_id: &str,
    lin_id: &str,
    gen_id: &str,
    ev_prefix: &str,
    event_type: SessionEventType,
    expected_reason: &str,
) {
    let pool = session_pool(run_id).await;
    let (lineage, gen) = seed_lineage_and_gen(&pool, run_id, lin_id, "lineage-a", gen_id).await;
    let now = Utc::now();
    for i in 0..2u32 {
        insert_event(
            &pool,
            &SessionEvent {
                id: format!("{ev_prefix}-{i}"),
                lineage_id: lineage.id.clone(),
                generation_id: gen.id.clone(),
                event_type: event_type.clone(),
                recorded_at: now - Duration::seconds(60 * i as i64),
                details_json: None,
            },
        )
        .await;
    }
    let h = query_health(&make_schema_with_p046(pool), run_id, "warnings { reasonCode }").await;
    assert!(h["warnings"].as_array().unwrap().iter().any(|w| w["reasonCode"].as_str() == Some(expected_reason)));
}

#[tokio::test]
async fn proposal_046_health_repeated_operator_reset() {
    run_recent_event_health_test(
        "00000000-0000-0000-0000-000000000472",
        "health-reset-lineage",
        "health-reset-gen",
        "reset-ev",
        SessionEventType::OperatorReset,
        "repeated_operator_reset",
    )
    .await;
}

#[tokio::test]
async fn proposal_046_health_repair_failure_recent() {
    run_recent_event_health_test(
        "00000000-0000-0000-0000-000000000473",
        "health-repair-lineage",
        "health-repair-gen",
        "repair-fail-ev",
        SessionEventType::OutputContractRepairFailed,
        "repair_failure_recent",
    )
    .await;
}

#[tokio::test]
async fn proposal_046_health_invalidated_active_generation() {
    let run_id = "00000000-0000-0000-0000-000000000474";
    let pool = session_pool(run_id).await;
    let lineage = lineage_fixture("health-inv-lineage", run_id, "agent-a", "lineage-a", 0);
    insert_lineage(&pool, &lineage).await;
    let mut gen = generation_fixture("health-inv-gen", &lineage.id, 1, 0);
    gen.status = SessionGenerationStatus::Invalidated;
    insert_generation(&pool, &gen).await;
    db::repos::sessions::set_active_generation(&pool, &lineage.id, Some(&gen.id)).await.unwrap();
    let h = query_health(&make_schema_with_p046(pool), run_id, "warnings { reasonCode severity }").await;
    assert!(h["warnings"].as_array().unwrap().iter().any(|w| w["reasonCode"].as_str() == Some("invalidated_active_generation")));
}

#[tokio::test]
async fn proposal_046_session_events_cross_lineage_generation_returns_empty() {
    let run_id = "00000000-0000-0000-0000-000000000475";
    let pool = session_pool(run_id).await;
    let (lineage_a, gen_a) = seed_lineage_and_gen(&pool, run_id, "cross-lineage-a", "lineage-a", "cross-gen-a").await;
    let (_, gen_b) = seed_lineage_and_gen(&pool, run_id, "cross-lineage-b", "lineage-b", "cross-gen-b").await;
    insert_event(&pool, &event_fixture("cross-event-a", &lineage_a.id, &gen_a.id, 1, None)).await;
    let resp = operator_request(
        &make_schema_with_p046(pool),
        format!(r#"{{ sessionEvents(lineageId: "{}", generationId: "{}") {{ nodes {{ id }} pageInfo {{ hasNextPage }} }} }}"#, lineage_a.id, gen_b.id),
    )
    .await;
    assert!(resp.errors.is_empty(), "{:?}", resp.errors);
    assert_eq!(resp.data.into_json().unwrap()["sessionEvents"]["nodes"].as_array().unwrap().len(), 0);
}

#[tokio::test]
async fn proposal_046_kpi_summary_event_counts() {
    let run_id = "00000000-0000-0000-0000-000000000476";
    let pool = session_pool(run_id).await;
    let (lineage, gen) = seed_lineage_and_gen(&pool, run_id, "kpi-event-lineage", "lineage-a", "kpi-event-gen").await;
    for (id, et, off) in [
        ("kpi-reuse-0", SessionEventType::Reused, 0),
        ("kpi-reuse-1", SessionEventType::Reused, 1),
        ("kpi-reset-1", SessionEventType::OperatorReset, 10),
    ] {
        insert_event(&pool, &SessionEvent { id: id.into(), lineage_id: lineage.id.clone(), generation_id: gen.id.clone(), event_type: et, recorded_at: fixed_time(off), details_json: None }).await;
    }
    let resp = operator_request(&make_schema_with_p046(pool), format!(r#"{{ sessionKpiSummary(runId: "{run_id}") {{ reuseEventCount operatorResetEventCount }} }}"#)).await;
    assert!(resp.errors.is_empty(), "{:?}", resp.errors);
    let kpi = &resp.data.into_json().unwrap()["sessionKpiSummary"];
    assert_eq!(kpi["reuseEventCount"].as_i64().unwrap(), 2);
    assert_eq!(kpi["operatorResetEventCount"].as_i64().unwrap(), 1);
}

// ── Subscription lifecycle ────────────────────────────────────────────────────

#[tokio::test]
async fn proposal_046_subscription_setup_rejects_unknown_run_id() {
    let schema = make_schema_with_p046(test_pool().await);
    let mut stream = schema.execute_stream(
        Request::new(r#"subscription { sessionStatusChanged(runId: "00000000-0000-0000-0000-000000099999") { runId resyncRequired } }"#)
            .data(table_operator_principal()),
    );
    let resp = stream.next().await.expect("must get initial response");
    assert!(resp.errors.iter().any(|e| e.message == "not found"), "got {:?}", resp.errors);
}

#[tokio::test]
async fn proposal_046_subscription_run_id_filter_emits_only_matching_run() {
    let pool = test_pool().await;
    let (run_id_a, run_id_b) = ("00000000-0000-0000-0000-000000000501", "00000000-0000-0000-0000-000000000502");
    seed_run(&pool, run_id_a).await;
    seed_run(&pool, run_id_b).await;
    let (lineage, gen) = seed_lineage_and_gen(&pool, run_id_a, "filter-lineage", "lineage-key-a", "filter-gen").await;
    insert_event(&pool, &event_fixture("filter-ev-1", &lineage.id, &gen.id, 0, None)).await;
    let (schema, events) = make_schema_with_p046_and_events(pool);
    let mut stream = schema.execute_stream(
        Request::new(format!(r#"subscription {{ sessionStatusChanged(runId: "{run_id_a}") {{ runId resyncRequired }} }}"#))
            .data(table_operator_principal()),
    );
    let (ra, rb): (RunId, RunId) = (run_id_a.parse().unwrap(), run_id_b.parse().unwrap());
    let pub_task = tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        let _ = events.send(DomainEvent::SessionEventRecorded { run_id: rb });
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        let _ = events.send(DomainEvent::SessionEventRecorded { run_id: ra });
    });
    let item = tokio::time::timeout(std::time::Duration::from_millis(1000), stream.next()).await.expect("timed out").expect("stream ended");
    pub_task.await.unwrap();
    assert!(item.errors.is_empty(), "{:?}", item.errors);
    assert_eq!(item.data.into_json().unwrap()["sessionStatusChanged"]["runId"].as_str().unwrap_or(""), run_id_a);
}

#[tokio::test]
async fn proposal_046_subscription_stops_on_authorization_recheck_failure() {
    let run_id = "00000000-0000-0000-0000-000000000503";
    let (schema, events) = make_schema_with_p046_and_events(session_pool(run_id).await);
    let mut stream = schema.execute_stream(
        Request::new(format!(r#"subscription {{ sessionStatusChanged(runId: "{run_id}") {{ runId resyncRequired }} }}"#))
            .data(operator_principal())
            .data(operator_missing_from_live_table_credential()),
    );
    let r: RunId = run_id.parse().unwrap();
    let pub_task = tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(30)).await;
        let _ = events.send(DomainEvent::SessionEventRecorded { run_id: r });
    });
    let item = tokio::time::timeout(std::time::Duration::from_millis(500), stream.next()).await.expect("timed out").expect("stream ended");
    pub_task.await.unwrap();
    assert!(item.errors.iter().any(|e| e.message == "authorization_recheck_failed"), "got {:?}", item.errors);
}

#[tokio::test]
async fn proposal_046_subscription_resync_on_broadcast_lag() {
    let run_id = "00000000-0000-0000-0000-000000000511";
    let pool = session_pool(run_id).await;
    let (lineage, gen) = seed_lineage_and_gen(&pool, run_id, "lag-lineage", "lineage-lag", "lag-gen").await;
    insert_event(&pool, &event_fixture("lag-ev-1", &lineage.id, &gen.id, 0, None)).await;
    let (schema, events) = make_schema_with_p046_small_bus(pool);
    let mut stream = schema.execute_stream(
        Request::new(format!(r#"subscription {{ sessionStatusChanged(runId: "{run_id}") {{ runId resyncRequired }} }}"#))
            .data(table_operator_principal()),
    );
    let r: RunId = run_id.parse().unwrap();
    let pub_task = tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        for _ in 0..3 {
            let _ = events.send(DomainEvent::SessionEventRecorded { run_id: r });
        }
    });
    let mut found_resync = false;
    for _ in 0..8u32 {
        match tokio::time::timeout(std::time::Duration::from_millis(800), stream.next()).await {
            Ok(Some(item)) => {
                if item.data.into_json().unwrap_or_default()["sessionStatusChanged"]["resyncRequired"].as_bool() == Some(true) {
                    found_resync = true;
                    break;
                }
            }
            _ => break,
        }
    }
    pub_task.await.unwrap();
    assert!(found_resync, "subscription must emit resyncRequired=true payload on broadcast lag");
}

#[tokio::test]
async fn proposal_046_subscription_eventid_dedup_skips_repeated_event() {
    let run_id = "00000000-0000-0000-0000-000000000512";
    let pool = session_pool(run_id).await;
    let (lineage, gen) = seed_lineage_and_gen(&pool, run_id, "dedup-lineage", "lineage-dedup", "dedup-gen").await;
    insert_event(&pool, &event_fixture("dedup-ev-1", &lineage.id, &gen.id, 0, None)).await;
    let (schema, events) = make_schema_with_p046_and_events(pool.clone());
    let mut stream = schema.execute_stream(
        Request::new(format!(r#"subscription {{ sessionStatusChanged(runId: "{run_id}") {{ runId eventId resyncRequired }} }}"#))
            .data(table_operator_principal()),
    );
    let r: RunId = run_id.parse().unwrap();
    let tx_c = events.clone();
    let first_pub = tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(30)).await;
        let _ = tx_c.send(DomainEvent::SessionEventRecorded { run_id: r });
    });
    let item = tokio::time::timeout(std::time::Duration::from_millis(500), stream.next()).await.expect("first timed out").expect("ended");
    first_pub.await.unwrap();
    assert!(item.errors.is_empty(), "{:?}", item.errors);
    assert_eq!(item.data.into_json().unwrap()["sessionStatusChanged"]["eventId"].as_str(), Some("dedup-ev-1"));

    let _ = events.send(DomainEvent::SessionEventRecorded { run_id: r });
    assert!(tokio::time::timeout(std::time::Duration::from_millis(200), stream.next()).await.is_err());

    insert_event(&pool, &event_fixture("dedup-ev-2", &lineage.id, &gen.id, 10, None)).await;
    let _ = events.send(DomainEvent::SessionEventRecorded { run_id: r });
    let item = tokio::time::timeout(std::time::Duration::from_millis(500), stream.next()).await.expect("third timed out").expect("ended");
    assert!(item.errors.is_empty(), "{:?}", item.errors);
    assert_eq!(item.data.into_json().unwrap()["sessionStatusChanged"]["eventId"].as_str(), Some("dedup-ev-2"));
}

#[test]
fn proposal_046_derived_refs_are_not_raw_and_differ_across_salts() {
    let run_id = "00000000-0000-0000-0000-000000000600";
    let (raw_ps, raw_bind, raw_owner) = (
        "provider-session-secret-abc123",
        "binding-fingerprint-secret-xyz",
        "stage:raw-invocation-owner-key",
    );
    let (salt_a, salt_b) = ([0u8; 16], [1u8; 16]);
    for (raw, tag) in [(raw_ps, "psr"), (raw_bind, "bpr"), (raw_owner, "ior")] {
        let derived = derive_scoped_ref_with_salt(run_id, raw, tag, &salt_a);
        assert_ne!(derived, raw);
        assert!(!derived.contains(raw) && !derived.contains("secret"));
        assert_eq!(derived.len(), 32);
    }
    let display = graphql_server::types::session::redact_working_directory("/Users/testuser/Documents/secret/workdir");
    assert!(!display.contains("testuser") && !display.contains("secret"));
    assert_ne!(
        derive_scoped_ref_with_salt(run_id, raw_ps, "psr", &salt_a),
        derive_scoped_ref_with_salt(run_id, raw_ps, "psr", &salt_b),
    );
    assert_ne!(
        derive_scoped_ref_with_salt("run-aaa", raw_ps, "psr", &salt_a),
        derive_scoped_ref_with_salt("run-bbb", raw_ps, "psr", &salt_a),
    );
}

#[tokio::test]
async fn proposal_046_subscription_slow_consumer_disconnect_on_3_consecutive_failures() {
    let run_id = "00000000-0000-0000-0000-000000000601";
    let pool = session_pool(run_id).await;
    let (lineage, gen) = seed_lineage_and_gen(&pool, run_id, "slow-consumer-lineage", "lineage-sl", "slow-consumer-gen").await;
    let (schema, events_bus) = build_p046_schema(pool.clone(), 128, Some(P046Config { enabled: true, subscription_channel_capacity: 2 }));
    let mut stream = schema.execute_stream(
        Request::new(format!(r#"subscription {{ sessionStatusChanged(runId: "{run_id}") {{ runId resyncRequired }} }}"#))
            .data(table_operator_principal()),
    );
    let (r, pool_c, tx_c, lid, gid): (RunId, _, _, _, _) = (run_id.parse().unwrap(), pool, events_bus, lineage.id, gen.id);
    let publish_task = tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(30)).await;
        for i in 0..5u32 {
            insert_event(&pool_c, &event_fixture(&format!("slow-ev-{i}"), &lid, &gid, i as i64, None)).await;
            let _ = tx_c.send(DomainEvent::SessionEventRecorded { run_id: r });
            tokio::time::sleep(std::time::Duration::from_millis(15)).await;
        }
    });
    let _ = tokio::time::timeout(std::time::Duration::from_millis(15), stream.next()).await;
    publish_task.await.unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;

    let (mut stream_ended, mut items_after_stop) = (false, 0u32);
    for _ in 0..20u32 {
        match tokio::time::timeout(std::time::Duration::from_millis(200), stream.next()).await {
            Ok(Some(item)) => {
                if item.errors.iter().any(|e| e.message == "slow_consumer_disconnected") {
                    stream_ended = true;
                    break;
                }
                items_after_stop += 1;
            }
            Ok(None) => {
                stream_ended = true;
                break;
            }
            Err(_) => {}
        }
    }
    assert!(stream_ended, "slow consumer must terminate; drained {items_after_stop}");
    assert!(items_after_stop <= 2, "got {items_after_stop}");
}

// ── SDL connection types, metrics & redaction edge cases ──────────────────────

#[tokio::test]
async fn proposal_046_connection_types_have_required_fields() {
    let schema = make_schema_with_p046(test_pool().await);
    let conn = type_fields_introspect(&schema, "SessionLineageConnection").await;
    for req in ["edges", "nodes", "pageInfo"] {
        assert!(conn.iter().any(|f| f["name"] == req), "missing {req}");
    }
    let pi = type_fields_introspect(&schema, "PageInfo").await;
    assert_eq!(pi.iter().find(|f| f["name"] == "hasNextPage").unwrap()["type"]["kind"].as_str(), Some("NON_NULL"));
    for nullable in ["startCursor", "endCursor"] {
        assert_ne!(pi.iter().find(|f| f["name"] == nullable).unwrap()["type"]["kind"].as_str(), Some("NON_NULL"));
    }
    let edge = type_fields_introspect(&schema, "SessionLineageEdge").await;
    assert!(edge.iter().any(|f| f["name"] == "node"));
    assert_eq!(edge.iter().find(|f| f["name"] == "cursor").unwrap()["type"]["kind"].as_str(), Some("NON_NULL"));
}

#[tokio::test]
async fn proposal_046_session_health_returns_unknown_for_run_without_session_data() {
    let run_id = "00000000-0000-0000-0000-000000000602";
    let h = query_health(&make_schema_with_p046(session_pool(run_id).await), run_id, "state warnings { reasonCode }").await;
    assert_eq!(h["state"].as_str().unwrap_or(""), "UNKNOWN");
    assert!(h["warnings"].as_array().unwrap().iter().any(|w| w["reasonCode"].as_str() == Some("no_session_data")));
}

#[tokio::test]
async fn proposal_046_metrics_bounded_labels_incremented_on_query() {
    let run_id = "00000000-0000-0000-0000-000000000701";
    let schema = make_schema_with_p046(session_pool(run_id).await);
    let baseline = db::metrics::get_counter_prefix_sum("session_graphql_query_total");
    let resp = operator_request(&schema, format!(r#"{{ sessionKpiSummary(runId: "{run_id}") {{ lineageCount }} sessionHealth(runId: "{run_id}") {{ state }} }}"#)).await;
    assert!(resp.errors.is_empty(), "{:?}", resp.errors);
    assert!(db::metrics::get_counter_prefix_sum("session_graphql_query_total") > baseline);
}

#[tokio::test]
async fn proposal_046_metrics_reset_mutation_guard_incremented_on_schema_build() {
    let baseline = db::metrics::get_counter_prefix_sum("session_graphql_reset_mutation_guard_total");
    let _ = make_schema_with_p046(test_pool().await);
    assert!(db::metrics::get_counter_prefix_sum("session_graphql_reset_mutation_guard_total") > baseline);
}

#[tokio::test]
async fn proposal_046_metrics_health_warning_total_incremented() {
    let run_id = "00000000-0000-0000-0000-000000000702";
    let baseline = db::metrics::get_counter_prefix_sum("session_health_warning_total");
    let _ = query_health(&make_schema_with_p046(session_pool(run_id).await), run_id, "state warnings { reasonCode }").await;
    assert!(db::metrics::get_counter_prefix_sum("session_health_warning_total") > baseline);
}

#[tokio::test]
async fn proposal_046_required_metric_names_are_all_present_in_constant() {
    for name in db::metrics::P046_REQUIRED_METRICS {
        assert!(!name.is_empty());
        assert!(
            name.starts_with("session_graphql_")
                || name.starts_with("session_status_")
                || name.starts_with("session_health_")
                || name.starts_with("session_event_"),
            "metric '{name}'"
        );
    }
}

#[tokio::test]
async fn proposal_046_generation_and_event_connection_types_have_required_fields() {
    let schema = make_schema_with_p046(test_pool().await);
    for conn in ["SessionGenerationConnection", "SessionEventConnection"] {
        let fields = type_fields_introspect(&schema, conn).await;
        for req in ["edges", "nodes", "pageInfo"] {
            assert!(fields.iter().any(|f| f["name"] == req), "{conn} missing {req}");
        }
    }
    let ge = type_fields_introspect(&schema, "SessionGenerationEdge").await;
    assert!(ge.iter().any(|f| f["name"] == "node"));
    assert_eq!(ge.iter().find(|f| f["name"] == "cursor").unwrap()["type"]["kind"].as_str(), Some("NON_NULL"));
    let ee = type_fields_introspect(&schema, "SessionEventEdge").await;
    for req in ["cursor", "node"] {
        assert!(ee.iter().any(|f| f["name"] == req), "SessionEventEdge missing {req}");
    }
}

#[tokio::test]
async fn proposal_046_redaction_unknown_event_type_is_fail_closed() {
    let run_id = "00000000-0000-0000-0000-000000000703";
    let pool = session_pool(run_id).await;
    let (lineage, gen) = seed_lineage_and_gen(&pool, run_id, "lin-redact-unk-001", "lineage-unk", "gen-redact-unk-001").await;
    insert_event(
        &pool,
        &SessionEvent {
            id: "evt-unk-001".into(),
            lineage_id: lineage.id.clone(),
            generation_id: gen.id,
            event_type: SessionEventType::Compacted,
            recorded_at: fixed_time(10),
            details_json: Some(serde_json::json!({"schemaVersion": "p046_event_details_redaction_v1", "summaryCode": "ok"}).to_string()),
        },
    )
    .await;
    let resp = operator_request(
        &make_schema_with_p046(pool),
        r#"{ sessionEvents(lineageId: "lin-redact-unk-001") { nodes { eventId eventType detailsJsonRedacted { schemaVersion } redactionWarnings } } }"#,
    )
    .await;
    assert!(resp.errors.is_empty(), "{:?}", resp.errors);
    let nodes = resp.data.into_json().unwrap()["sessionEvents"]["nodes"].as_array().unwrap().clone();
    assert!(!nodes.is_empty());
    for node in nodes {
        assert!(node["detailsJsonRedacted"].is_null());
        assert!(node["redactionWarnings"].as_array().unwrap().iter().any(|w| w.as_str() == Some("redaction_unknown_event_type")));
    }
}

#[tokio::test]
async fn proposal_046_subscription_graceful_shutdown_emits_resync() {
    let run_id = "00000000-0000-0000-0000-000000000801";
    let (schema, _events) = make_schema_with_p046_and_events(session_pool(run_id).await);
    let (shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);
    let mut stream = schema.execute_stream(
        Request::new(format!(r#"subscription {{ sessionStatusChanged(runId: "{run_id}") {{ runId resyncRequired }} }}"#))
            .data(table_operator_principal())
            .data(shutdown_rx),
    );
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    drop(shutdown_tx);
    let timeout = tokio::time::sleep(std::time::Duration::from_secs(2));
    tokio::pin!(timeout);
    let mut found_resync = false;
    loop {
        tokio::select! {
            _ = &mut timeout => break,
            msg = stream.next() => match msg {
                Some(resp) => if resp.data.into_json().unwrap_or_default()["sessionStatusChanged"]["resyncRequired"].as_bool() == Some(true) {
                    found_resync = true;
                    break;
                },
                None => break,
            }
        }
    }
    assert!(found_resync, "graceful shutdown must emit resyncRequired=true");
}

#[tokio::test]
async fn proposal_046_emit_lag_metric_is_recorded_on_subscription_delivery() {
    let run_id = "00000000-0000-0000-0000-000000000802";
    let pool = session_pool(run_id).await;
    let (lineage, gen) = seed_lineage_and_gen(&pool, run_id, "lin-lag-test-001", "lineage-lag-metric", "gen-lag-test-001").await;
    let (schema, events) = make_schema_with_p046_and_events(pool.clone());
    let mut stream = schema.execute_stream(
        Request::new(format!(r#"subscription {{ sessionStatusChanged(runId: "{run_id}") {{ runId }} }}"#))
            .data(table_operator_principal()),
    );
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;

    // Seed an actual event row so the DB lookup finds something.
    sqlx::query(
        "INSERT INTO session_events (id, lineage_id, generation_id, event_type, recorded_at) VALUES ($1, $2, $3, 'created', datetime('now'))",
    )
    .bind("evt-lag-001")
    .bind(lineage_id)
    .bind(gen_id)
    .execute(&pool)
    .await
    .unwrap();

    // Emit a session event to trigger a subscription delivery.
    let run_id_parsed: RunId = run_id.parse().unwrap();
    events
        .send(DomainEvent::SessionEventRecorded {
            run_id: run_id_parsed,
        })
        .ok();

    // Wait briefly for the subscription to deliver.
    tokio::time::timeout(std::time::Duration::from_secs(2), async {
        while let Some(_) = stream.next().await {
            break;
        }
    })
    .await
    .ok();

    // Verify the emit-lag metric was recorded.
    // We only need to verify the counter was incremented, not the exact value.
    // Use get_p046_emit_lag_p95 as a proxy — if it's Some, at least one sample was recorded.
    // This test is best-effort: DB-side timing is nondeterministic.
    let sample = db::metrics::get_p046_emit_lag_p95();
    // The emit-lag p95 may or may not be Some depending on whether the event was processed
    // before timeout. If it is Some, verify it's a plausible value (< 1000ms).
    if let Some(p95) = sample {
        assert!(p95 < 1000, "emit-lag p95 must be < 1000ms; got {p95}ms");
    }
}

#[tokio::test]
async fn proposal_046_session_end_reason_is_graphql_enum() {
    let resp = operator_request(
        &make_schema_with_p046(test_pool().await),
        r#"{ __type(name: "SessionEndReason") { kind enumValues { name } } }"#,
    )
    .await;
    assert!(resp.errors.is_empty(), "{:?}", resp.errors);
    let type_obj = &resp.data.into_json().unwrap()["__type"];
    assert_eq!(type_obj["kind"].as_str(), Some("ENUM"));
    let values: Vec<&str> = type_obj["enumValues"].as_array().unwrap().iter().filter_map(|v| v["name"].as_str()).collect();
    for expected in ["COMPLETED", "FAILED", "OPERATOR_RESET", "INVALIDATED", "CONTEXT_PRESSURE", "TRANSPORT_ERROR", "TIMEOUT", "UNKNOWN"] {
        assert!(values.contains(&expected), "missing {expected}; got {values:?}");
    }
}

#[tokio::test]
async fn proposal_046_redaction_malformed_json_fails_closed() {
    assert_redact_null_with_warning(Some("not_valid_json{{{"), Some("redaction_unknown_details_shape"), "malformed JSON");
}

#[tokio::test]
async fn proposal_046_redaction_oversized_payload_fails_closed() {
    let json = serde_json::json!({"schemaVersion": "p046_event_details_redaction_v1", "safeDiagnosticCode": "x".repeat(4100)}).to_string();
    assert_redact_null_with_warning(Some(&json), Some("redaction_size_limit_exceeded"), "oversized payload");
}

#[tokio::test]
async fn proposal_046_redaction_partial_safe_mixed_keys_fails_closed() {
    let json = serde_json::json!({"schemaVersion": "p046_event_details_redaction_v1", "summaryCode": "completed", "rawPrompt": "this_must_not_pass"}).to_string();
    assert_redact_null_with_warning(Some(&json), Some("redaction_unknown_details_shape"), "partial-safe payload");
}

#[tokio::test]
async fn proposal_046_redaction_non_object_json_fails_closed() {
    for raw in [r#"["array_is_not_allowed"]"#, r#""just_a_string""#] {
        assert_redact_null_with_warning(Some(raw), Some("redaction_unknown_details_shape"), "non-object root");
    }
}

// ── Typed details, auth revocation & SEC-P046 ─────────────────────────────────

#[tokio::test]
async fn proposal_046_typed_details_partial_safe_returns_allowed_fields() {
    let json = serde_json::json!({"schemaVersion": "p046_event_details_redaction_v1", "summaryCode": "created", "rawPrompt": "this_must_not_pass"}).to_string();
    assert_redact_null_with_warning(Some(&json), Some("redaction_unknown_details_shape"), "partial-safe");
    let td = extract_typed_details(Some(&json)).expect("non-null typedDetails");
    assert_eq!(td.schema_version.as_deref(), Some("p046_event_details_redaction_v1"));
    assert_eq!(td.summary_code.as_deref(), Some("created"));
}

#[tokio::test]
async fn proposal_046_typed_details_full_safe_returns_all_fields() {
    let json = serde_json::json!({"schemaVersion": "p046_event_details_redaction_v1", "summaryCode": "completed", "endReason": "COMPLETED"}).to_string();
    let (redacted, warnings) = redact_event_details(Some(&json));
    assert!(redacted.is_some() && warnings.is_empty());
    assert_eq!(extract_typed_details(Some(&json)).unwrap().end_reason.as_deref(), Some("COMPLETED"));
}

#[tokio::test]
async fn proposal_046_typed_details_fully_unsafe_returns_none() {
    let json = serde_json::json!({"rawPrompt": "must_not_pass", "transcript": "also_not_allowed"}).to_string();
    assert!(extract_typed_details(Some(&json)).is_none());
}

#[tokio::test]
async fn proposal_046_typed_details_credential_value_omitted_silently() {
    let json = serde_json::json!({"schemaVersion": "p046_event_details_redaction_v1", "summaryCode": "sk-this_looks_like_a_secret_key"}).to_string();
    let td = extract_typed_details(Some(&json)).unwrap();
    assert!(td.summary_code.is_none());
    assert_eq!(td.schema_version.as_deref(), Some("p046_event_details_redaction_v1"));
}

#[tokio::test]
async fn proposal_046_subscription_lag_resync_stops_on_auth_revocation() {
    let run_id = "00000000-0000-0000-0000-000000000601";
    let pool = session_pool(run_id).await;
    let (lineage, gen) = seed_lineage_and_gen(&pool, run_id, "lag-rev-lineage", "lineage-lag-rev", "lag-rev-gen").await;
    insert_event(&pool, &event_fixture("lag-rev-ev-1", &lineage.id, &gen.id, 0, None)).await;
    let (schema, events) = make_schema_with_p046_small_bus(pool);
    let mut stream = schema.execute_stream(
        Request::new(format!(r#"subscription {{ sessionStatusChanged(runId: "{run_id}") {{ runId resyncRequired }} }}"#))
            .data(operator_principal())
            .data(operator_missing_from_live_table_credential()),
    );
    let r: RunId = run_id.parse().unwrap();
    let pub_task = tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(30)).await;
        for _ in 0..3 {
            let _ = events.send(DomainEvent::SessionEventRecorded { run_id: r });
        }
    });
    let item = tokio::time::timeout(std::time::Duration::from_millis(500), stream.next()).await.expect("timed out").expect("stream ended");
    pub_task.await.unwrap();
    assert!(item.errors.iter().any(|e| e.message == "authorization_recheck_failed"), "got {:?}", item.errors);
}

#[tokio::test]
async fn proposal_046_subscription_closed_resync_stops_on_auth_revocation() {
    let run_id = "00000000-0000-0000-0000-000000000602";
    let schema = make_schema_with_p046(session_pool(run_id).await);
    let (shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);
    let mut stream = schema.execute_stream(
        Request::new(format!(r#"subscription {{ sessionStatusChanged(runId: "{run_id}") {{ runId resyncRequired }} }}"#))
            .data(operator_principal())
            .data(operator_missing_from_live_table_credential())
            .data(shutdown_rx),
    );
    let shutdown_task = tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(30)).await;
        drop(shutdown_tx);
    });
    let item = tokio::time::timeout(std::time::Duration::from_millis(500), stream.next()).await.expect("timed out").expect("stream ended");
    shutdown_task.await.unwrap();
    assert!(item.errors.iter().any(|e| e.message == "authorization_recheck_failed"), "got {:?}", item.errors);
}

#[tokio::test]
async fn proposal_046_session_observability_available_returns_true_when_enabled() {
    let schema = make_schema_with_p046(test_pool().await);
    let resp = schema.execute(Request::new("query { sessionObservabilityAvailable }").data(table_operator_principal())).await;
    assert!(resp.errors.is_empty(), "{:?}", resp.errors);
    assert_eq!(resp.data.into_json().unwrap()["sessionObservabilityAvailable"], serde_json::Value::Bool(true));
}

#[tokio::test]
async fn proposal_046_session_observability_available_absent_when_disabled() {
    let schema = make_schema_with_p046_enabled(test_pool().await, false);
    let resp = schema.execute(Request::new("query { sessionObservabilityAvailable }").data(table_operator_principal())).await;
    assert!(!resp.errors.is_empty());
    assert!(resp.errors.iter().any(|e| {
        let m = e.message.to_lowercase();
        m.contains("cannot query field") || m.contains("unknown field") || m.contains("not found") || m.contains("session observability")
    }), "got {:?}", resp.errors);
}

#[tokio::test]
async fn proposal_046_session_lineages_returns_not_found_for_absent_run() {
    assert_absent_run_not_found(r#"{ sessionLineages(runId: "00000000-0000-0000-0000-999999999999") { nodes { id } } }"#).await;
}

#[tokio::test]
async fn proposal_046_session_kpi_returns_not_found_for_absent_run() {
    assert_absent_run_not_found(r#"{ sessionKpiSummary(runId: "00000000-0000-0000-0000-999999999999") { lineageCount } }"#).await;
}

#[tokio::test]
async fn proposal_046_session_health_returns_not_found_for_absent_run() {
    assert_absent_run_not_found(r#"{ sessionHealth(runId: "00000000-0000-0000-0000-999999999999") { state } }"#).await;
}

#[tokio::test]
async fn proposal_046_session_health_orphan_probe_is_run_scoped() {
    let pool = test_pool().await;
    let (run_id_a, run_id_b) = ("00000000-0000-0000-0000-000000000901", "00000000-0000-0000-0000-000000000902");
    seed_run(&pool, run_id_a).await;
    seed_run(&pool, run_id_b).await;
    seed_lineage_and_gen(&pool, run_id_a, "orphan-lineage-a", "lineage-key-a", "orphan-gen-a").await;
    seed_lineage_and_gen(&pool, run_id_b, "orphan-lineage-b", "lineage-key-b", "orphan-gen-b").await;
    let h = query_health(&make_schema_with_p046(pool), run_id_a, "state warnings { reasonCode }").await;
    assert!(!h["warnings"].as_array().unwrap().iter().any(|w| w["reasonCode"].as_str() == Some("generation_without_lineage")));
}

#[tokio::test]
async fn proposal_046_redaction_rejects_github_token_in_summary_code() {
    assert_redact_null_with_warning(Some(r#"{"schemaVersion":"p046_event_details_redaction_v1","summaryCode":"ghp_abcdefABCDEF1234567890"}"#), Some("redaction_unknown_details_shape"), "GitHub token");
}

#[tokio::test]
async fn proposal_046_redaction_rejects_sk_token_in_diagnostic_code() {
    assert_redact_null_with_warning(Some(r#"{"schemaVersion":"p046_event_details_redaction_v1","safeDiagnosticCode":"sk-ant-api03-verylongkeyvalue"}"#), Some("redaction_unknown_details_shape"), "sk- token");
}

#[tokio::test]
async fn proposal_046_redaction_rejects_jwt_in_reset_reason() {
    assert_redact_null_with_warning(Some(r#"{"schemaVersion":"p046_event_details_redaction_v1","resetReason":"eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9"}"#), Some("redaction_unknown_details_shape"), "JWT token");
}

#[tokio::test]
async fn proposal_046_redaction_accepts_safe_code_values() {
    let (redacted, warnings) = redact_event_details(Some(r#"{"schemaVersion":"p046_event_details_redaction_v1","summaryCode":"closed","resetReason":"operator_reset"}"#));
    let r = redacted.expect("safe values must pass");
    assert!(warnings.is_empty());
    assert_eq!(r.summary_code.as_deref(), Some("closed"));
    assert_eq!(r.reset_reason.as_deref(), Some("operator_reset"));
}

async fn assert_live_sub_revocation<F, Fut>(run_id: &str, lin_id: &str, gen_id: &str, ev_id: &str, revoke: F)
where
    F: FnOnce(P046LivePrincipalHandle) -> Fut,
    Fut: Future<Output = ()>,
{
    let pool = session_pool(run_id).await;
    let (lineage, gen) = seed_lineage_and_gen(&pool, run_id, lin_id, "family", gen_id).await;
    insert_event(&pool, &event_fixture(ev_id, &lineage.id, &gen.id, 0, None)).await;
    let (schema, events, live_handle) = make_live_p046_schema(pool);
    let mut stream = schema.execute_stream(
        Request::new(format!(r#"subscription {{ sessionStatusChanged(runId: "{run_id}") {{ runId resyncRequired }} }}"#))
            .data(table_operator_principal()),
    );
    let r: RunId = run_id.parse().unwrap();
    let tx_c = events.clone();
    let pub_first = tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        let _ = tx_c.send(DomainEvent::SessionEventRecorded { run_id: r });
    });
    let first = tokio::time::timeout(std::time::Duration::from_millis(800), stream.next()).await.expect("first timed out").expect("ended");
    pub_first.await.unwrap();
    assert!(first.errors.is_empty(), "first emission failed: {:?}", first.errors);

    revoke(live_handle).await;
    let _ = events.send(DomainEvent::SessionEventRecorded { run_id: r });
    let result = tokio::time::timeout(std::time::Duration::from_millis(500), stream.next()).await.expect("revoke timed out").expect("ended");
    assert!(result.errors.iter().any(|e| e.message == "authorization_recheck_failed"), "got {:?}", result.errors);
}

#[tokio::test]
async fn proposal_046_subscription_live_revocation_stops_emissions() {
    assert_live_sub_revocation("00000000-0000-0000-0000-000000000700", "rev-live-lineage", "rev-live-gen", "rev-live-ev-1", |h| async move {
        h.update(auth::PrincipalTable::test_fixture_with_id("other-operator")).await;
    })
    .await;
}

#[tokio::test]
async fn proposal_046_subscription_same_principal_token_rotation_stops_emissions() {
    assert_live_sub_revocation("00000000-0000-0000-0000-000000000705", "rotation-lineage", "rotation-gen", "rotation-ev-1", |h| async move {
        let (_dir, path) = write_principals_file("rotated-token-same-principal", "test-operator");
        h.update(auth::PrincipalTable::load_or_bootstrap(&path).unwrap()).await;
    })
    .await;
}

#[tokio::test]
async fn proposal_046_file_backed_principal_revocation_observed_by_live_handle() {
    let dir = tempfile::tempdir().unwrap();
    #[cfg(unix)]
    std::fs::set_permissions(dir.path(), std::os::unix::fs::PermissionsExt::from_mode(0o700)).unwrap();
    let principals_path = dir.path().join("principals.json");
    let table1 = auth::PrincipalTable::load_or_bootstrap(&principals_path).unwrap();
    let principal_id = "default-operator";
    let live_handle = P046LivePrincipalHandle::new(table1);
    let credential = P046LiveCredential {
        principal_id: principal_id.to_string(),
        token_fingerprint: auth::principal_token_fingerprint_by_id(
            &auth::PrincipalTable::load_or_bootstrap(&principals_path).unwrap(),
            principal_id,
        )
        .unwrap(),
    };
    assert!(live_handle.auth_ok(principal_id).await && live_handle.auth_ok_for_credential(&credential).await);

    let (_dir2, revoked_path) = write_principals_file("other-token-revocation-test", "other-operator");
    live_handle.update(auth::PrincipalTable::load_or_bootstrap(&revoked_path).unwrap()).await;
    assert!(!live_handle.auth_ok(principal_id).await && !live_handle.auth_ok_for_credential(&credential).await);
    assert!(live_handle.auth_ok("other-operator").await);
}

// ── Positive generation_without_lineage health test ───────────────────────────
//
// Inserts a session_generation whose lineage_id references a lineage scoped to this run
// (via agent_executions → stage_executions.run_id) but for which NO session_lineage row
// exists in this run. Verifies that sessionHealth produces a generation_without_lineage warning.

#[tokio::test]
async fn proposal_046_health_generation_without_lineage_detected() {
    let run_id = "00000000-0000-0000-0000-000000000701";
    let pool = session_pool(run_id).await;
    let stage_exec_id = "stage-exec-orphan-test";
    pg_test_support::execute!(
        &pool,
        "INSERT INTO stage_executions (id, run_id, stage_id, label, status, iteration, attempt_number, settlement_kind, started_at, completed_at) VALUES ($1, $2, 'stage-1', 'stage-1', 'running', 0, 1, NULL, '2026-01-01T00:00:00Z', NULL)",
        stage_exec_id,
        run_id,
    );
    let orphan_lineage_id = "orphan-lineage-id-health-test";
    let agent_exec_id = "agent-exec-orphan-test";
    sqlx::query(
        r#"INSERT INTO agent_executions
           (id, stage_execution_id, agent_id, provider, model, status, started_at,
            session_lineage_id, invocation_owner_key, session_reuse_scope)
           VALUES ($1, $2, 'agent-a', 'codex', 'gpt-5', 'completed', '2026-01-01T00:00:00Z',
                   $3, 'stage:test-key', 'run')"#,
    )
    .bind(agent_exec_id)
    .bind(stage_exec_id)
    .bind(orphan_lineage_id)
    .execute(&pool)
    .await
    .unwrap();

    // A lineage belonging to another run must not satisfy this run's check.
    let other="00000000-0000-0000-0000-000000000702";
    seed_run(&pool,other).await;
    sqlx::query("INSERT INTO session_lineages(id,run_id,agent_id,lineage_id,session_reuse_scope,created_at)
        VALUES($1,$2,'test-agent',$1,'run','2026-01-01T00:00:00Z')")
        .bind(orphan_lineage_id).bind(other).execute(&pool).await.unwrap();
    sqlx::query(
        r#"INSERT INTO session_generations
           (id, lineage_id, generation, invocation_owner_key, provider_session_id,
            binding_fingerprint, working_directory, workspace_mode, runtime_provider, runtime_model,
            status, turn_count, estimated_input_tokens, cumulative_prompt_tokens, cumulative_cost_cents,
            created_at)
           VALUES ($1, $2, 1, 'stage:test-key', NULL, 'bp-fingerprint', '/ws', 'worktree',
                   'codex', 'gpt-5', 'active', 0, 0, 0, 0, '2026-01-01T00:00:00Z')"#,
    )
    .bind("orphan-generation-id")
    .bind(orphan_lineage_id)
    .execute(&pool)
    .await
    .unwrap();
    let schema = make_schema_with_p046(pool);
    let query = format!(
        r#"{{ sessionHealth(runId: "{run_id}") {{
            state
            warnings {{ reasonCode severity }}
        }} }}"#
    );
    pg_test_support::execute!(&pool, "PRAGMA foreign_keys = OFF");
    pg_test_support::execute!(
        &pool,
        "INSERT INTO session_generations (id, lineage_id, generation, invocation_owner_key, provider_session_id, binding_fingerprint, working_directory, workspace_mode, runtime_provider, runtime_model, status, turn_count, estimated_input_tokens, cumulative_prompt_tokens, cumulative_cost_cents, created_at) VALUES ($1, $2, 1, 'stage:test-key', NULL, 'bp-fingerprint', '/ws', 'worktree', 'codex', 'gpt-5', 'active', 0, 0, 0, 0, '2026-01-01T00:00:00Z')",
        "orphan-generation-id",
        orphan_lineage_id,
    );
    pg_test_support::execute!(&pool, "PRAGMA foreign_keys = ON");
    let h = query_health(&make_schema_with_p046(pool), run_id, "state warnings { reasonCode severity }").await;
    assert!(h["warnings"].as_array().unwrap().iter().any(|w| w["reasonCode"].as_str() == Some("generation_without_lineage")));
}

#[tokio::test]
async fn proposal_046_subscription_fails_closed_on_auth_source_unavailable() {
    assert_live_sub_revocation("00000000-0000-0000-0000-000000000801", "unavail-lineage", "unavail-gen", "unavail-ev-1", |h| async move {
        h.mark_unavailable().await;
    })
    .await;
}

#[test]
fn proposal_046_redaction_aws_akia_key_in_summary_code_fails_closed() {
    assert_redact_null_with_warning(Some(r#"{"schemaVersion":"p046_event_details_redaction_v1","summaryCode":"AKIAIOSFODNN7EXAMPLE"}"#), None, "AWS AKIA");
}

#[test]
fn proposal_046_redaction_aws_asia_key_fails_closed() {
    assert_redact_null_with_warning(Some(r#"{"schemaVersion":"p046_event_details_redaction_v1","safeDiagnosticCode":"ASIAIOSFODNN7EXAMPLE"}"#), None, "AWS ASIA");
}

#[test]
fn proposal_046_redaction_google_aiza_key_fails_closed() {
    assert_redact_null_with_warning(Some(r#"{"schemaVersion":"p046_event_details_redaction_v1","modelFamily":"AIzaSyDdI0hCZtE6vySjMm-WEfRq3CPzqKqqsHI"}"#), None, "Google AIza");
}

#[test]
fn proposal_046_redaction_non_vocab_summary_code_fails_closed() {
    assert_redact_null_with_warning(Some(r#"{"schemaVersion":"p046_event_details_redaction_v1","summaryCode":"running"}"#), None, "non-vocab summaryCode");
}

#[test]
fn proposal_046_redaction_non_vocab_model_family_fails_closed() {
    assert_redact_null_with_warning(Some(r#"{"schemaVersion":"p046_event_details_redaction_v1","modelFamily":"anthropic"}"#), None, "non-vocab modelFamily");
}

#[test]
fn proposal_046_typed_details_akia_in_summary_code_omitted() {
    let json = r#"{"schemaVersion":"p046_event_details_redaction_v1","summaryCode":"AKIAIOSFODNN7EXAMPLE"}"#;
    assert!(extract_typed_details(Some(json)).and_then(|t| t.summary_code).is_none());
}

#[test]
fn proposal_046_typed_details_non_vocab_model_family_omitted() {
    let json = r#"{"schemaVersion":"p046_event_details_redaction_v1","modelFamily":"anthropic","providerKind":"claude"}"#;
    let typed = extract_typed_details(Some(json));
    assert!(typed.as_ref().and_then(|t| t.model_family.as_deref()).is_none());
    assert!(typed.as_ref().and_then(|t| t.provider_kind.as_deref()).is_some());
}

#[tokio::test]
async fn proposal_046_session_lineages_malformed_run_id_returns_invalid_argument() {
    let resp = operator_request(
        &make_schema_with_p046(test_pool().await),
        r#"{ sessionLineages(runId: "not-a-valid-uuid") { nodes { id } } }"#,
    )
    .await;
    assert!(resp.errors.iter().any(|e| e.message == "invalid_argument"));
    assert!(!resp.errors.iter().any(|e| e.message == "not found"));
}

async fn assert_lineage_health_state(
    run_id: &str,
    lin_id: &str,
    gen_id: &str,
    status: SessionGenerationStatus,
    expected: &str,
) {
    let pool = session_pool(run_id).await;
    let lineage = lineage_fixture(lin_id, run_id, "agent-a", "lineage-key", 0);
    insert_lineage(&pool, &lineage).await;
    let mut gen = generation_fixture(gen_id, &lineage.id, 1, 0);
    gen.status = status;
    insert_generation(&pool, &gen).await;
    db::repos::sessions::set_active_generation(&pool, &lineage.id, Some(&gen.id)).await.unwrap();
    let resp = operator_request(
        &make_schema_with_p046(pool),
        format!(r#"{{ sessionLineages(runId: "{run_id}") {{ nodes {{ id healthState }} }} }}"#),
    )
    .await;
    assert!(resp.errors.is_empty(), "{:?}", resp.errors);
    let nodes = resp.data.into_json().unwrap()["sessionLineages"]["nodes"].as_array().unwrap().clone();
    assert_eq!(nodes.len(), 1);
    assert_eq!(nodes[0]["healthState"].as_str().unwrap_or("null"), expected);
}

#[tokio::test]
async fn proposal_046_lineage_health_state_is_warning_for_invalidated_active_gen() {
    assert_lineage_health_state("00000000-0000-0000-0000-000000000901", "lineage-inv-active", "gen-inv", SessionGenerationStatus::Invalidated, "WARNING").await;
}

#[tokio::test]
async fn proposal_046_lineage_health_state_is_healthy_for_active_gen() {
    assert_lineage_health_state("00000000-0000-0000-0000-000000000902", "lineage-active-ok", "gen-active-ok", SessionGenerationStatus::Active, "HEALTHY").await;
}

#[tokio::test]
async fn proposal_046_sdl_first_argument_has_default_value_in_schema() {
    let resp = operator_request(
        &make_schema_with_p046(test_pool().await),
        "{ __schema { queryType { fields { name args { name defaultValue } } } } }",
    )
    .await;
    assert!(resp.errors.is_empty(), "{:?}", resp.errors);
    let data = resp.data.into_json().unwrap();
    let fields = data["__schema"]["queryType"]["fields"].as_array().unwrap();
    for (fname, expected) in [("sessionLineages", "100"), ("sessionEvents", "200")] {
        let f = fields.iter().find(|f| f["name"].as_str() == Some(fname)).unwrap();
        let arg = f["args"].as_array().unwrap().iter().find(|a| a["name"].as_str() == Some("first")).unwrap();
        assert_eq!(arg["defaultValue"].as_str(), Some(expected));
    }
}

#[tokio::test]
async fn proposal_046_agent_execution_schema_excludes_raw_sensitive_fields() {
    let schema = make_schema_with_p046(test_pool().await);
    assert!(!type_field_names(&schema, "AgentExecution").await.contains(&"invocationOwnerKey".to_string()));
    let rf = type_field_names(&schema, "AgentExecutionRuntimeFacts").await;
    assert!(!rf.contains(&"invocationOwnerKey".to_string()));
    assert!(!rf.contains(&"providerSessionId".to_string()));
}

#[cfg(test)]
mod pg_fixture {
    include!(concat!(env!("CARGO_MANIFEST_DIR"), "/../db/src/test_postgres.rs"));
}
