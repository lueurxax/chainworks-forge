//! P116 over MCP: what an operator may read and decide on.
#[path = "../../engine/tests/support/p116.rs"]
mod fixture;
#[path = "../../graphql-server/tests/support/p116_release.rs"]
mod release;

use anyhow::Result;
use base64::{engine::general_purpose::STANDARD, Engine};
use db::repos::human_presentations::{
    self as human,
    approvals::{self as presentation, ContextReadback},
    COMPONENT_CHUNK_BYTES,
};
use domain::human_presentations::{self as wire, HumanPart, PresentationError};
use engine::{command_handler::CommandHandler, event_bus, work_queue::WorkQueue};
use fixture::*;
use mcp_server::{
    human_files,
    protocol::{JsonRpcError, JsonRpcRequest, JsonRpcResponse},
    server::McpServer,
    tools::approvals,
};
use release::{allow, deny, revoke_before_admission};
use serde_json::{json, Value};
use sqlx::PgPool;
use std::{collections::BTreeMap, sync::Arc};

const STAGE_ID: &str = "state_6_implementation_approval";
const CALLER_REQUEST_ID: &str = "31c0c6eb-5acd-4989-b591-1ae38d095b87";
const TRANSPORT_REQUEST_ID: &str = "p116-transport-correlation";
/// The two public spellings of one tool.
const RESOLVE: [&str; 2] = ["approvals.resolve", "approvals_resolve"];
/// A second immutable gate in its own run.
const OTHER: RequestIds = RequestIds {
    run: "00000000-0000-4000-8000-000000000010",
    approval: "00000000-0000-4000-8000-000000000011",
    gate: "00000000-0000-4000-8000-000000000012",
    producer: "00000000-0000-4000-8000-000000000013",
};

fn operator() -> auth::Principal {
    auth::Principal::new("test-operator", auth::PrincipalClass::Operator)
}

fn scoped(runs: &[&str]) -> auth::Principal {
    let run_scope = Some(runs.iter().map(|run| run.to_string()).collect());
    auth::Principal { run_scope, ..operator() }
}

fn server(pool: &PgPool) -> McpServer {
    let handler =
        CommandHandler::new(pool.clone(), event_bus::new_bus(8), WorkQueue::new(pool.clone()));
    McpServer::new(pool.clone(), Arc::new(handler), auth::PrincipalTable::test_fixture())
}

async fn call(server: &McpServer, method: &str, params: Value, caller: &auth::Principal) -> JsonRpcResponse {
    let id = json!(uuid::Uuid::new_v4().to_string());
    let request = JsonRpcRequest {
        jsonrpc: "2.0".into(),
        id: Some(id.clone()),
        method: method.into(),
        params: Some(params),
    };
    let response = mcp_server::request_context::scope_request_id(
        Some(TRANSPORT_REQUEST_ID.to_owned()),
        server.handle_request(request, caller),
    )
    .await;
    assert_eq!(response.id, Some(id));
    response
}

async fn resolve_as(server: &McpServer, tool: &str, arguments: Value, caller: &auth::Principal) -> JsonRpcResponse {
    call(server, "tools/call", json!({"name": tool, "arguments": arguments}), caller).await
}

async fn resolve(server: &McpServer, arguments: Value) -> JsonRpcResponse {
    resolve_as(server, "approvals.resolve", arguments, &operator()).await
}

fn assert_denial(response: JsonRpcResponse, public_code: &str) -> JsonRpcError {
    assert!(response.result.is_none(), "{response:?}");
    let error = response.error.expect("expected a JSON-RPC error");
    let data = error.data.as_ref().expect("expected structured error data");
    assert_eq!(data["code"], public_code, "{error:?}");
    assert_eq!(data["request_id"], TRANSPORT_REQUEST_ID, "{error:?}");
    error
}

fn content(response: JsonRpcResponse) -> Result<Value> {
    assert!(response.error.is_none(), "{:?}", response.error);
    Ok(serde_json::from_str(response.result.unwrap()["content"][0]["text"].as_str().unwrap())?)
}

fn accepted(response: JsonRpcResponse) -> Result<Value> {
    let content = content(response)?;
    assert_eq!(content["status"], "accepted");
    assert_eq!(content["request_id"], CALLER_REQUEST_ID);
    Ok(content)
}

fn arguments(by_id: bool, resolution: &str) -> Value {
    let mut args = json!({
        "resolution": resolution,
        "comment": "Reviewed the retained material",
        "caller_request_id": CALLER_REQUEST_ID,
    });
    if by_id {
        args["approval_id"] = json!(APPROVAL);
    } else {
        args["run_id"] = json!(RUN);
        args["stage_id"] = json!(STAGE_ID);
    }
    args
}

fn witnessed(by_id: bool, resolution: &str, context: &ContextReadback) -> Value {
    let mut args = arguments(by_id, resolution);
    args["request_version"] = json!(context.request_version);
    args["bundle_sha256"] = json!(context.bundle_sha256);
    args
}

fn with(mut args: Value, field: &str, value: impl Into<Value>) -> Value {
    args[field] = value.into();
    args
}

fn without(mut args: Value, field: &str) -> Value {
    args.as_object_mut().unwrap().remove(field);
    args
}

fn new_key() -> String {
    uuid::Uuid::new_v4().to_string()
}

async fn ready(pool: &PgPool) -> Result<ContextReadback> {
    let context = presentation::refresh_approval(pool, APPROVAL).await?.unwrap();
    assert_eq!(context.state, "ready");
    Ok(context)
}

/// Commands, saved decisions and queued work.
async fn writes(pool: &PgPool) -> Result<(i64, i64, i64)> {
    Ok(sqlx::query_as("SELECT (SELECT COUNT(*) FROM command_journal),(SELECT COUNT(*) FROM approval_presentation_decisions),(SELECT COUNT(*) FROM work_items)")
        .fetch_one(pool).await?)
}

async fn stored(pool: &PgPool, approval: &str) -> Result<(String, Option<String>)> {
    Ok(sqlx::query_as("SELECT decision,comment FROM approvals WHERE id=$1")
        .bind(approval).fetch_one(pool).await?)
}

async fn assert_pending_without_writes(pool: &PgPool) -> Result<()> {
    assert_eq!(stored(pool, APPROVAL).await?.0, "requested");
    let (commands, decisions, _) = writes(pool).await?;
    assert_eq!((commands, decisions), (0, 0));
    Ok(())
}

#[tokio::test]
async fn p116_mcp_refuses_a_missing_stale_or_unusable_version_on_both_routes() -> Result<()> {
    let pool = fixture().await?;
    let old = ready(&pool).await?;
    let risk = [("score_lift_backlog".into(), "New accepted risk".into())].into();
    publish(&pool, 1, "risk-updated-for-mcp", &risk).await?;
    let current = ready(&pool).await?;
    assert_eq!((old.request_version, current.request_version), (1, 2));
    // The changed input itself queued one refresh of the gate.
    let before = writes(&pool).await?;
    let server = server(&pool);
    for by_id in [false, true] {
        let full = witnessed(by_id, "approve", &current);
        for (args, code) in [
            (arguments(by_id, "approve"), "PRESENTATION_CONTEXT_REQUIRED"),
            (without(full.clone(), "bundle_sha256"), "PRESENTATION_CONTEXT_REQUIRED"),
            (without(full.clone(), "request_version"), "PRESENTATION_CONTEXT_REQUIRED"),
            (with(full.clone(), "request_version", "2"), "PRESENTATION_CONTEXT_REQUIRED"),
            (witnessed(by_id, "approve", &old), "APPROVAL_VERSION_CONFLICT"),
            (with(full.clone(), "bundle_sha256", json!(old.bundle_sha256)), "APPROVAL_VERSION_CONFLICT"),
            // The frozen plan selects the contract, never the caller.
            (with(full.clone(), "presentation_contract", "legacy"), "APPROVAL_CONTRACT_MISMATCH"),
        ] {
            let error = assert_denial(resolve(&server, args).await, code);
            if code == "PRESENTATION_CONTEXT_REQUIRED" {
                assert!(error.message.contains("Upgrade your client"), "{error:?}");
            }
            assert_pending_without_writes(&pool).await?;
        }
    }

    // The accepted decision could not continue, so it is not accepted.
    sqlx::query("UPDATE runs SET catalog_snapshot_json='fixture-private-catalog' WHERE id=$1")
        .bind(RUN).execute(&pool).await?;
    for by_id in [false, true] {
        let refused = resolve(&server, witnessed(by_id, "approve", &current)).await;
        let error = assert_denial(refused, "PRESENTATION_UNAVAILABLE");
        assert!(!format!("{error:?}").contains("fixture-private-catalog"));
        assert_pending_without_writes(&pool).await?;
    }
    assert_eq!(writes(&pool).await?, before, "a refused decision queues no work");
    Ok(())
}

#[tokio::test]
async fn p116_mcp_unavailable_material_cannot_settle() -> Result<()> {
    let pool = fixture().await?;
    let context = ready(&pool).await?;
    damage_saved(&pool, context.version_id.as_deref().unwrap(), Some("presentation"), Damage::Remove).await?;
    let refused = resolve(&server(&pool), witnessed(true, "approve", &context)).await;
    assert_denial(refused, "PRESENTATION_UNAVAILABLE");
    assert_pending_without_writes(&pool).await
}

#[tokio::test]
async fn p116_mcp_legacy_rejects_witness_but_settles_without_it() -> Result<()> {
    for by_id in [false, true] {
        for (resolution, outcome) in [("approve", "granted"), ("reject", "rejected")] {
            let pool = fixture_mode(false).await?;
            let server = server(&pool);
            let comment = "Retained long rationale ".repeat(150);
            let legacy = with(arguments(by_id, resolution), "comment", comment.clone());
            for (field, value) in [
                ("request_version", json!(i64::MAX as u64 + 1)),
                ("request_version", json!(1)),
                ("request_version", json!(null)),
                ("request_version", json!("1")),
                ("bundle_sha256", json!("a".repeat(64))),
                ("bundle_sha256", json!(null)),
                ("bundle_sha256", json!(17)),
            ] {
                let refused = resolve(&server, with(legacy.clone(), field, value)).await;
                assert_denial(refused, "APPROVAL_CONTRACT_MISMATCH");
                assert_pending_without_writes(&pool).await?;
            }
            let first = accepted(resolve(&server, legacy.clone()).await)?;
            let replay = resolve_as(&server, RESOLVE[1], legacy, &operator()).await;
            assert_eq!(accepted(replay)?, first);
            assert_eq!(stored(&pool, APPROVAL).await?, (outcome.to_owned(), Some(comment)));
            let (commands, decisions, _) = writes(&pool).await?;
            assert_eq!((commands, decisions), (1, 0));
        }
    }
    Ok(())
}

#[tokio::test]
async fn p116_mcp_preserves_accepted_replay_after_database_reopen() -> Result<()> {
    type Saved = (String, String, String);
    async fn saved(pool: &PgPool) -> Result<Vec<Saved>> {
        Ok(sqlx::query_as("SELECT d.decision,d.journal_id,j.request_id FROM approval_presentation_decisions d JOIN command_journal j ON j.id=d.journal_id")
            .fetch_all(pool).await?)
    }
    for by_id in [false, true] {
        for (decision, opposite) in [("approve", "reject"), ("reject", "approve")] {
            let root = tempfile::tempdir()?;
            let pool = stored_fixture(root.path(), true).await?;
            let context = ready(&pool).await?;
            // The two provenance hints are optional next to the identifier.
            let mut command = with(witnessed(by_id, decision, &context), "run_id", RUN);
            command["stage_id"] = json!(STAGE_ID);
            let first = accepted(resolve(&server(&pool), command.clone()).await)?;
            let before = saved(&pool).await?;
            assert_eq!(before.len(), 1);
            assert_eq!((before[0].0.as_str(), before[0].2.as_str()), (decision, CALLER_REQUEST_ID));

            pool.close().await;
            let pool = reopen(root.path()).await?;
            let server = server(&pool);
            assert_eq!(accepted(resolve(&server, command.clone()).await)?, first);
            for (field, value) in [
                ("comment", json!("A different rationale")),
                ("resolution", json!(opposite)),
                ("request_version", json!(2)),
                ("bundle_sha256", json!("f".repeat(64))),
            ] {
                let refused = resolve(&server, with(command.clone(), field, value)).await;
                assert_denial(refused, "IDEMPOTENCY_CONFLICT");
            }
            assert_eq!(saved(&pool).await?, before);
            assert_eq!(writes(&pool).await?.0, 1);
            pool.close().await;
        }
    }
    Ok(())
}

#[tokio::test]
async fn p116_mcp_cross_run_key_reuse_requires_original_material_access() -> Result<()> {
    let pool = fixture().await?;
    add_request(&pool, &OTHER, true).await?;
    let context = ready(&pool).await?;
    let other = presentation::refresh_approval(&pool, OTHER.approval).await?.unwrap();
    let server = server(&pool);
    let both = scoped(&[RUN, OTHER.run]);
    let original = witnessed(true, "approve", &context);
    accepted(resolve_as(&server, RESOLVE[0], original.clone(), &both).await)?;
    let before = writes(&pool).await?;

    // The key belongs to another decision, so it is refused before the version
    // is compared with the gate that is still pending.
    let by_id = with(witnessed(true, "approve", &other), "approval_id", OTHER.approval);
    let by_stage = with(witnessed(false, "approve", &other), "run_id", OTHER.run);
    for args in [&by_id, &by_stage] {
        let conflict = resolve_as(&server, RESOLVE[0], args.clone(), &both).await;
        assert_denial(conflict, "IDEMPOTENCY_CONFLICT");
        let restricted = resolve_as(&server, RESOLVE[0], args.clone(), &scoped(&[OTHER.run])).await;
        assert_denial(restricted, "PRESENTATION_NOT_FOUND");
    }
    deny(&pool).await?;
    for args in [by_id, by_stage, original] {
        let refused = resolve_as(&server, RESOLVE[0], args, &both).await;
        let error = assert_denial(refused, "PRESENTATION_NOT_FOUND");
        assert!(!format!("{error:?}").contains(APPROVAL));
    }
    assert_eq!(stored(&pool, OTHER.approval).await?.0, "requested");
    assert_eq!(writes(&pool).await?, before);
    Ok(())
}

#[tokio::test]
async fn p116_mcp_late_new_commands_conflict_on_both_routes_and_aliases() -> Result<()> {
    let pool = fixture().await?;
    let context = ready(&pool).await?;
    let server = server(&pool);
    let original = witnessed(true, "approve", &context);
    let first = accepted(resolve(&server, original.clone()).await)?;
    let before = writes(&pool).await?;
    let late = |by_id, decision| {
        with(witnessed(by_id, decision, &context), "caller_request_id", new_key())
    };
    for tool in RESOLVE {
        for by_id in [false, true] {
            for decision in ["approve", "reject"] {
                let refused = resolve_as(&server, tool, late(by_id, decision), &operator()).await;
                assert_eq!(assert_denial(refused, "APPROVAL_NOT_ACTIONABLE").code, -32009);
            }
        }
        // The same decision may come back through the other route.
        let replay = witnessed(false, "approve", &context);
        assert_eq!(accepted(resolve_as(&server, tool, replay, &operator()).await)?, first);
    }
    for by_id in [false, true] {
        let foreign = scoped(&[OTHER.run]);
        let refused = resolve_as(&server, RESOLVE[0], late(by_id, "reject"), &foreign).await;
        assert_denial(refused, "INTERNAL");
    }
    deny(&pool).await?;
    for args in [late(false, "reject"), late(true, "reject"), original] {
        assert_denial(resolve(&server, args).await, "PRESENTATION_NOT_FOUND");
    }
    assert_eq!(writes(&pool).await?, before, "a refused command leaves no trace");
    Ok(())
}

#[tokio::test]
async fn p116_mcp_reason_alias_keeps_the_complete_rationale_and_exact_replay() -> Result<()> {
    const TEXT: &str = "Exact retained rationale — reviewed";
    for by_id in [false, true] {
        for (alias, other) in [("reason", "comment"), ("comment", "reason")] {
            let pool = fixture().await?;
            let context = ready(&pool).await?;
            let server = server(&pool);
            let bare = without(witnessed(by_id, "approve", &context), "comment");
            let first = accepted(resolve(&server, with(bare.clone(), alias, TEXT)).await)?;
            assert_eq!(stored(&pool, APPROVAL).await?.1.as_deref(), Some(TEXT));
            assert_eq!(accepted(resolve(&server, with(bare.clone(), other, TEXT)).await)?, first);
            // A changed or a dropped rationale is a different command.
            for changed in [with(bare.clone(), alias, "Changed rationale"), bare] {
                assert_denial(resolve(&server, changed).await, "IDEMPOTENCY_CONFLICT");
            }
            let (commands, decisions, _) = writes(&pool).await?;
            assert_eq!((commands, decisions), (1, 1));
        }
    }
    Ok(())
}

#[tokio::test]
async fn p116_mcp_malformed_or_ambiguous_fields_are_rejected_without_writes() -> Result<()> {
    let pool = fixture().await?;
    let context = ready(&pool).await?;
    let server = server(&pool);
    for by_id in [false, true] {
        let bare = without(witnessed(by_id, "approve", &context), "comment");
        for invalid in [
            json!({"reason": null}),
            json!({"reason": 42}),
            json!({"reason": "x".repeat(2049)}),
            json!({"comment": null}),
            json!({"comment": false}),
            json!({"reason": "one", "comment": "two"}),
            json!({"reason": "same", "comment": "same"}),
            json!({"unexpected_field": "ignored"}),
            json!({"subject_kind": null}),
        ] {
            let mut command = bare.clone();
            command.as_object_mut().unwrap().extend(invalid.as_object().unwrap().clone());
            let refused = resolve(&server, command).await;
            let error = assert_denial(refused, "APPROVAL_INVALID_PARAMS");
            assert_eq!(error.code, -32602, "{invalid}");
        }
        // An error without a public code says nothing about its input.
        let marker = "APPROVAL_VERSION_CONFLICT: undisclosed input";
        let error = assert_denial(resolve(&server, arguments(by_id, marker)).await, "INTERNAL");
        assert_eq!((error.code, error.message.as_str()), (-32603, "INTERNAL"));
        assert!(!format!("{error:?}").contains(marker));
    }
    assert_pending_without_writes(&pool).await
}

async fn list(server: &McpServer, caller: &auth::Principal) -> Result<Value> {
    content(call(server, "tools/call", json!({"name": "approvals.list", "arguments": {}}), caller).await)
}

#[tokio::test]
async fn p116_mcp_list_offers_a_version_only_when_it_is_ready() -> Result<()> {
    let pool = fixture().await?;
    add_legacy_request(&pool).await?;
    let server = server(&pool);
    let row = |rows: &Value, id: &str| {
        rows.as_array().unwrap().iter().find(|row| row["subject_id"] == id).unwrap().clone()
    };
    let assert_waiting = |row: &Value| {
        assert_eq!(row["presentation_contract"], "immutable_v1");
        assert_eq!(row["presentation_state"], "preparing");
        for key in ["bundle_sha256", "human_file_version_id", "readback_ref"] {
            assert!(row[key].is_null(), "{key}: {row}");
        }
    };
    let rows = list(&server, &operator()).await?;
    assert_waiting(&row(&rows, APPROVAL));
    assert_eq!(row(&rows, LEGACY_APPROVAL)["presentation_contract"], "legacy");
    assert!(row(&rows, LEGACY_APPROVAL).get("bundle_sha256").is_none());

    let context = ready(&pool).await?;
    let version = context.version_id.unwrap();
    let offered = row(&list(&server, &operator()).await?, APPROVAL);
    assert_eq!(offered["presentation_state"], "ready");
    assert_eq!(offered["request_version"], 1);
    assert_eq!(offered["bundle_sha256"], json!(context.bundle_sha256));
    assert_eq!(offered["human_file_version_id"], version);
    assert_eq!(offered["readback_ref"], format!("run://{RUN}/human-files/{version}/manifest"));

    sqlx::query("UPDATE approval_presentation_requests SET state='preparing' WHERE approval_id=$1")
        .bind(APPROVAL).execute(&pool).await?;
    assert_waiting(&row(&list(&server, &operator()).await?, APPROVAL));
    let rows = list(&server, &scoped(&[LEGACY_RUN])).await?;
    assert_eq!(rows.as_array().unwrap().len(), 1);

    // An old gate keeps its link to the pinned proposal.
    let pool = fixture_mode(false).await?;
    let legacy = row(&list(&self::server(&pool), &operator()).await?, APPROVAL);
    assert_eq!(legacy["presentation_contract"], "legacy");
    assert_eq!(legacy["readback_ref"], format!("chainworks://runs/{RUN}/workflow-outputs/1/proposal_current"));
    Ok(())
}

#[tokio::test]
async fn p116_mcp_reads_wait_for_release_admission() -> Result<()> {
    for tail in ["manifest", "components/0/chunks/0", "", "approvals.list"] {
        let pool = fixture().await?;
        allow(&pool).await?;
        let version = ready(&pool).await?.version_id.unwrap();
        let (server, caller) = (server(&pool), operator());
        let path = if tail.is_empty() { String::new() } else { format!("{version}/{tail}") };
        let read = || async {
            match tail {
                "approvals.list" => list(&server, &caller).await,
                _ => human_files::read(&pool, RUN, &path, &caller).await,
            }
        };
        assert!(read().await?.to_string().contains(&version), "{tail}");
        let denied = revoke_before_admission(&pool, read()).await?;
        match tail {
            "" | "approvals.list" => assert_eq!(denied?, json!([]), "{tail}"),
            _ => assert_eq!(
                denied.unwrap_err().downcast_ref::<PresentationError>(),
                Some(&PresentationError::NotFound),
                "{tail}"
            ),
        }
    }
    Ok(())
}

#[tokio::test]
async fn p116_mcp_client_verifies_the_exact_manifest_and_bounded_component_bytes() -> Result<()> {
    // The hashes of these vectors were made independently of this code.
    let vectors: Value = serde_json::from_str(include_str!("../../../../examples/fixtures/p116/manifest-vectors.json"))?;
    for vector in vectors["vectors"].as_array().unwrap() {
        let bytes = vector["manifest_utf8"].as_str().unwrap().as_bytes();
        let hash = vector["bundle_sha256"].as_str().unwrap();
        let manifest = wire::verify_manifest(bytes, hash)?;
        let parts = vector["components"].as_array().unwrap().iter().map(|part| {
            let text = |key: &str| part[key].as_str().unwrap().to_owned();
            (text("id"), text("utf8").into_bytes())
        });
        wire::verify_components(&manifest, &parts.collect())?;
        assert!(wire::verify_manifest(&[bytes, b" "].concat(), hash).is_err());
    }

    let pool = fixture().await?;
    let context = ready(&pool).await?;
    let version = context.version_id.unwrap();
    let server = server(&pool);
    let resource = |suffix: String| json!({"uri": format!("run://{RUN}/human-files{suffix}")});
    let opened = |response: JsonRpcResponse| -> Result<Value> {
        assert!(response.error.is_none(), "{:?}", response.error);
        Ok(serde_json::from_str(response.result.unwrap()["contents"][0]["text"].as_str().unwrap())?)
    };
    let rows = opened(call(&server, "resources/read", resource(String::new()), &operator()).await)?;
    assert_eq!(rows.as_array().unwrap().len(), 1);
    assert_eq!(rows[0]["manifest_resource"], format!("run://{RUN}/human-files/{version}/manifest"));
    let path = format!("/{version}/manifest");
    let saved = opened(call(&server, "resources/read", resource(path.clone()), &operator()).await)?;
    assert_eq!(saved["bundle_sha256"], json!(context.bundle_sha256));
    let manifest = wire::verify_manifest(
        saved["manifest_utf8"].as_str().unwrap().as_bytes(),
        &context.bundle_sha256.unwrap(),
    )?;
    let mut components = BTreeMap::new();
    for (index, part) in manifest.parts.iter().enumerate() {
        let chunk = format!("/{version}/components/{index}/chunks/0");
        let chunk = opened(call(&server, "resources/read", resource(chunk), &operator()).await)?;
        assert_eq!(chunk["part_id"], part.id);
        assert_eq!(chunk["eof"], true);
        components.insert(part.id.clone(), STANDARD.decode(chunk["bytes_base64"].as_str().unwrap())?);
    }
    wire::verify_components(&manifest, &components)?;

    // A denied version and a missing one give the same answer.
    let agent = auth::Principal::new("test-operator", auth::PrincipalClass::Agent);
    for (suffix, caller) in [
        (String::new(), scoped(&[OTHER.run])),
        (path.clone(), scoped(&[OTHER.run])),
        (path, agent),
        (format!("/{}/manifest", new_key()), operator()),
        (format!("/{version}/components/99/chunks/0"), operator()),
        (format!("/{version}/components/0/chunks/1"), operator()),
        (format!("/{version}/components/00/chunks/0"), operator()),
    ] {
        let denied = call(&server, "resources/read", resource(suffix), &caller).await;
        assert_denial(denied, "PRESENTATION_NOT_FOUND");
    }
    assert!(human_files::read(&pool, OTHER.run, &format!("{version}/manifest"), &operator()).await.is_err());
    assert_eq!(writes(&pool).await?.0, 0);
    Ok(())
}

#[tokio::test]
async fn p116_mcp_component_paging_reads_only_the_requested_verified_chunk() -> Result<()> {
    let pool = fixture().await?;
    let version = ready(&pool).await?.version_id.unwrap();
    let mut manifest = human::read_human_file(&pool, RUN.parse()?, &version).await?.manifest;
    manifest.version_id = new_key();
    manifest.approval_id = None;
    manifest.request_version = None;
    manifest.proposal_sha256 = None;
    let bodies = BTreeMap::from([
        ("presentation".to_owned(), vec![b'a'; 2 * COMPONENT_CHUNK_BYTES]),
        ("sibling".to_owned(), b"Required sibling".to_vec()),
    ]);
    manifest.parts = bodies
        .iter()
        .map(|(id, body)| HumanPart {
            id: id.clone(),
            name: id.clone(),
            mime_type: "text/plain".into(),
            length: body.len() as u64,
            sha256: wire::sha256(body),
            required: true,
        })
        .collect();
    manifest.playback_order = vec!["presentation".into()];
    manifest.dependencies = vec!["sibling".into()];
    human::publish(&pool, &serde_json::to_vec(&manifest)?, &bodies, "bounded-chunk", "Human text").await?;

    // Storage damages the second chunk and loses the sibling.
    let changed = sqlx::query(
        "UPDATE public.publication_guards SET facts=jsonb_set(facts,'{body}',to_jsonb('\\x00'::text))
         WHERE store_id=current_setting('chainworks.store_id') AND relation='record_human_file_chunks'
           AND facts->>'object_sha256'=$1 AND (facts->>'ordinal')::bigint=1",
    )
    .bind(wire::sha256(&bodies["presentation"]))
    .execute(&pool)
    .await?;
    assert_eq!(changed.rows_affected(), 1);
    damage_saved(&pool, &manifest.version_id, Some("sibling"), Damage::Remove).await?;

    let caller = operator();
    let read = |chunk: usize| {
        let path = format!("{}/components/0/chunks/{chunk}", manifest.version_id);
        let (pool, caller) = (&pool, &caller);
        async move { human_files::read(pool, RUN, &path, caller).await }
    };
    let first = read(0).await?;
    assert_eq!(STANDARD.decode(first["bytes_base64"].as_str().unwrap())?, vec![b'a'; COMPONENT_CHUNK_BYTES]);
    assert_eq!(first["eof"], false);
    let damaged = read(1).await.unwrap_err();
    assert_eq!(damaged.downcast_ref::<PresentationError>(), Some(&PresentationError::Unavailable));
    let whole = human::read_human_file(&pool, RUN.parse()?, &manifest.version_id).await;
    assert!(whole.is_err(), "the full check still finds the damage");
    Ok(())
}

#[tokio::test]
async fn p116_mcp_discovery_describes_the_stage_and_mediation_routes() -> Result<()> {
    let pool = fixture().await?;
    let tools = call(&server(&pool), "tools/list", json!({}), &operator()).await.result.unwrap();
    let tools = tools["tools"].as_array().unwrap();
    let schema = &tools.iter().find(|tool| tool["name"] == RESOLVE[1]).unwrap()["inputSchema"];
    assert_eq!(schema["additionalProperties"], false);
    assert!(schema.get("required").is_none());
    assert_eq!(schema["if"]["properties"]["subject_kind"]["const"], "lead_mediation_confirmation");
    assert_eq!(schema["then"]["required"], json!(["run_id", "subject_id", "decision", "conflict_fingerprint", "idempotency_key"]));
    assert_eq!(schema["else"]["required"], json!(["resolution", "caller_request_id"]));
    // Provenance hints next to the identifier satisfy both branches.
    assert_eq!(schema["else"]["anyOf"], json!([{"required": ["approval_id"]}, {"required": ["run_id", "stage_id"]}]));
    assert_eq!(schema["else"]["not"]["required"], json!(["comment", "reason"]));
    for rule in ["anyOf", "oneOf", "allOf"] {
        assert!(schema.get(rule).is_none(), "{rule} at the root of the input schema");
    }
    assert_eq!(schema["type"], "object");
    assert_eq!(output_schema()["type"], "object");
    for (published, document) in [
        (schema.clone(), include_str!("../../../../docs/reference/mcp/p083/approvals.resolve.input.schema.json")),
        (output_schema(), include_str!("../../../../docs/reference/mcp/p083/approvals.resolve.output.schema.json")),
    ] {
        let document = without(without(serde_json::from_str(document)?, "$id"), "title");
        assert_eq!(document, published, "the reference document must match the code");
    }
    let fields = &schema["properties"];
    assert_eq!(fields["reason"]["maxLength"], 2048);
    assert_eq!(fields["decision"]["enum"], json!(["confirm", "manual_fallback"]));
    assert_eq!(fields["request_version"]["minimum"], 1);
    assert_eq!(fields["request_version"]["maximum"], i64::MAX);
    assert!(fields["bundle_sha256"].is_object());
    assert!(fields.get("presentation_contract").is_none());
    Ok(())
}

/// Evaluates every constraint the closed output schema uses. An unknown one
/// fails the test, so a later constraint cannot be ignored silently.
fn matches_schema(value: &Value, schema: &Value) -> bool {
    let Some(rules) = schema.as_object() else {
        return schema.as_bool() == Some(true);
    };
    rules.iter().all(|(rule, limit)| match rule.as_str() {
        "$id" | "$schema" | "title" | "description" => true,
        "anyOf" => limit.as_array().unwrap().iter().any(|branch| matches_schema(value, branch)),
        "const" => value == limit,
        "enum" => limit.as_array().unwrap().contains(value),
        "type" => match limit.as_str() {
            Some("object") => value.is_object(),
            Some("string") => value.is_string(),
            other => panic!("unhandled output type: {other:?}"),
        },
        "required" => limit.as_array().unwrap().iter().all(|key| value.get(key.as_str().unwrap()).is_some()),
        "additionalProperties" => {
            assert_eq!(limit, false);
            value.as_object().is_none_or(|v| v.keys().all(|key| schema["properties"].get(key).is_some()))
        }
        "properties" => limit
            .as_object()
            .unwrap()
            .iter()
            .all(|(key, rule)| value.get(key).is_none_or(|v| matches_schema(v, rule))),
        other => panic!("unhandled output constraint: {other}"),
    })
}

fn output_schema() -> Value {
    let tool = approvals::tool_specs().into_iter().find(|tool| tool.name == RESOLVE[0]);
    tool.and_then(|tool| tool.output_schema).unwrap()
}

#[tokio::test]
async fn p116_mcp_stage_output_matches_its_schema_and_never_a_mediation_hybrid() -> Result<()> {
    let schema = output_schema();
    for strict in [false, true] {
        let pool = fixture_mode(strict).await?;
        let command = if strict {
            witnessed(true, "approve", &ready(&pool).await?)
        } else {
            arguments(true, "approve")
        };
        let output = accepted(resolve(&server(&pool), command).await)?;
        assert!(matches_schema(&output, &schema), "{output}");
        assert!(!matches_schema(&with(output, "resolved", true), &schema));
    }
    for hybrid in [
        json!({"resolved": true, "journal_id": "journal", "status": "accepted"}),
        json!({"resolved": false, "journal_id": "incomplete"}),
    ] {
        assert!(!matches_schema(&hybrid, &schema), "{hybrid}");
    }
    Ok(())
}

#[tokio::test]
async fn p116_mcp_mediation_keeps_its_own_command_and_result() -> Result<()> {
    // Only this test of the binary reads the flag.
    engine::mediation::feature_flag::enable_phase_b_mediation();
    let pool = fixture().await?;
    let server = server(&pool);
    let schema = output_schema();
    let now = chrono::Utc::now().to_rfc3339();
    let mut commands = Vec::new();
    for (conflict, mediation, confirmation) in [
        ("open", "operator_confirmation_required", "pending"),
        ("late", "terminal_unverifiable", "expired"),
    ] {
        let (owner, subject) = (new_key(), new_key());
        let key = uuid::Uuid::now_v7().to_string();
        sqlx::query("INSERT INTO lead_conflict_mediations(id,run_id,conflict_id,conflict_fingerprint,lead_agent_id,status,confirmation_subject_id,created_at,updated_at) VALUES ($1,$2,$3,$3,'lead',$4,$5,$6,$6)")
            .bind(&owner).bind(RUN).bind(conflict).bind(mediation).bind(&subject).bind(&now).execute(&pool).await?;
        sqlx::query("INSERT INTO lead_mediation_confirmations(id,mediation_record_id,run_id,conflict_id,conflict_fingerprint,status,requested_at,idempotency_scope_key) VALUES ($1,$2,$3,$4,$4,$5,$6,$7)")
            .bind(&subject).bind(&owner).bind(RUN).bind(conflict).bind(confirmation).bind(&now).bind(&key).execute(&pool).await?;
        commands.push(json!({"subject_kind": "lead_mediation_confirmation", "subject_id": subject, "run_id": RUN,
            "decision": "confirm", "conflict_fingerprint": conflict, "idempotency_key": key, "comment": "Mediation rationale"}));
    }
    let (open, late) = (&commands[0], &commands[1]);
    let aliased = resolve(&server, with(open.clone(), "reason", "stage-only alias")).await;
    assert_denial(aliased, "APPROVAL_INVALID_PARAMS");
    let foreign = resolve_as(&server, RESOLVE[0], open.clone(), &scoped(&[OTHER.run])).await;
    assert_denial(foreign, "not_found");
    let elsewhere = with(open.clone(), "run_id", OTHER.run);
    let elsewhere = with(elsewhere, "idempotency_key", uuid::Uuid::now_v7().to_string());
    assert_denial(resolve(&server, elsewhere).await, "not_found");
    assert_eq!(writes(&pool).await?.0, 0);

    let settled = content(resolve_as(&server, RESOLVE[1], open.clone(), &operator()).await)?;
    assert!(matches_schema(&settled, &schema), "{settled}");
    assert_eq!(settled["resolved"], true);
    let saved: (String, Option<String>) =
        sqlx::query_as("SELECT status,resolution_comment FROM lead_mediation_confirmations WHERE id=$1")
            .bind(open["subject_id"].as_str()).fetch_one(&pool).await?;
    assert_eq!(saved, ("resolved".into(), Some("Mediation rationale".into())));

    let stale = content(resolve(&server, late.clone()).await)?;
    assert!(matches_schema(&stale, &schema), "{stale}");
    assert_eq!(stale["result"], "stale_or_terminal");
    assert_eq!(stale["subject_id"], late["subject_id"]);
    assert_eq!(writes(&pool).await?.1, 0, "a mediation saves no approval decision");
    Ok(())
}
