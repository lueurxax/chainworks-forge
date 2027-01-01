//! P116 over GraphQL: what an operator may see and decide on.
#[path = "../../engine/tests/support/p116.rs"]
mod fixture;
#[path = "support/p116_release.rs"]
mod release;
#[path = "support/schema.rs"]
mod schema_support;

use anyhow::Result;
use async_graphql::{Request, Response, Value};
use db::repos::human_presentations::{
    self as human,
    approvals::{self as presentation, ContextReadback},
};
use fixture::*;
use graphql_server::schema::AppSchema;
use release::{allow, deny, revoke_before_admission};
use schema_support::make_schema;
use serde_json::json;
use sqlx::PgPool;

const STAGE_ID: &str = "state_6_implementation_approval";
/// A second immutable gate in its own run.
const OTHER: RequestIds = RequestIds {
    run: "00000000-0000-4000-8000-000000000010",
    approval: "00000000-0000-4000-8000-000000000011",
    gate: "00000000-0000-4000-8000-000000000012",
    producer: "00000000-0000-4000-8000-000000000013",
};

fn principal() -> auth::Principal {
    let mut p = auth::resolve_bearer(
        "test-token-xxxxxxxxxxxxxxxxxxxxx",
        &auth::PrincipalTable::test_fixture(),
    )
    .unwrap();
    p.graphql_policy.as_mut().unwrap().allowed_mutations.push("approvalsResolve".into());
    p
}

fn scoped(run: &str) -> auth::Principal {
    auth::Principal { run_scope: Some(vec![run.into()]), ..principal() }
}

async fn read(schema: &AppSchema, query: &str, reader: auth::Principal) -> Result<serde_json::Value> {
    let response = schema.execute(Request::new(query).data(reader)).await;
    assert!(response.errors.is_empty(), "{:?}", response.errors);
    Ok(response.data.into_json()?)
}

async fn ready(pool: &PgPool) -> Result<ContextReadback> {
    let context = presentation::refresh_approval(pool, APPROVAL).await?.unwrap();
    assert_eq!(context.state, "ready");
    Ok(context)
}

async fn count(pool: &PgPool, table: &'static str) -> Result<i64> {
    let sql = format!("SELECT COUNT(*) FROM {table}");
    Ok(sqlx::query_scalar(sqlx::AssertSqlSafe(sql)).fetch_one(pool).await?)
}

/// Adapters 0 to 3: approveApproval, rejectApproval, and approvalsResolve with
/// each resolution.
fn mutation(adapter: usize, approval: &str, key: &str, witness: Option<&ContextReadback>) -> String {
    let extra = witness
        .map(|c| {
            let hash = c.bundle_sha256.as_deref().unwrap();
            format!(",requestVersion:{},bundleSha256:\"{hash}\"", c.request_version)
        })
        .unwrap_or_default();
    match adapter {
        0 => format!("mutation{{approveApproval(approvalId:\"{approval}\",requestId:\"{key}\"{extra}){{journalId approval{{id decision}}}}}}"),
        1 => format!("mutation{{rejectApproval(approvalId:\"{approval}\",reason:\"reviewed\",requestId:\"{key}\"{extra}){{journalId approval{{id decision}}}}}}"),
        _ => {
            let resolution = if adapter == 2 { "approve" } else { "reject" };
            format!("mutation{{approvalsResolve(approvalId:\"{approval}\",resolution:{resolution},callerRequestId:\"{key}\",comment:\"reviewed\"{extra}){{__typename ... on ApprovalsResolveSuccess{{journalId approval{{id decision}}}}}}}}")
        }
    }
}

fn new_key() -> String {
    uuid::Uuid::new_v4().to_string()
}

async fn resolve(schema: &AppSchema, mutation: &str, operator: auth::Principal) -> Response {
    schema.execute(Request::new(mutation).data(operator)).await
}

fn assert_refused(response: &Response, code: &str, protected: &[&str]) -> Result<()> {
    assert_eq!(response.data, Value::Null, "{response:?}");
    assert_eq!(response.errors.len(), 1, "{response:?}");
    assert_eq!(
        response.errors[0].extensions.as_ref().and_then(|ext| ext.get("code")),
        Some(&Value::from(code)),
        "{response:?}"
    );
    let wire = serde_json::to_string(response)?;
    for value in protected {
        assert!(!wire.contains(value), "{wire}");
    }
    Ok(())
}

const INBOX: &str = "{approvalInbox{id presentationContract presentationState requestVersion bundleSha256 humanFileVersionId availableActions disabledReason}}";

#[tokio::test]
async fn p116_inbox_offers_only_a_ready_version_in_the_callers_scope() -> Result<()> {
    let pool = fixture().await?;
    add_legacy_request(&pool).await?;
    let context = ready(&pool).await?;
    for run in [RUN, LEGACY_RUN] {
        db::repos::projections::rebuild_approval_inbox(&pool, run.parse()?).await?;
    }
    let schema = make_schema(pool.clone());
    let row = |value: serde_json::Value, id: &str| {
        let rows = value["approvalInbox"].as_array().unwrap().clone();
        rows.into_iter().find(|r| r["id"] == id).unwrap()
    };
    let offered = row(read(&schema, INBOX, principal()).await?, APPROVAL);
    assert_eq!(offered["presentationContract"], "immutable_v1");
    assert_eq!(offered["presentationState"], "ready");
    assert_eq!(offered["requestVersion"], 1);
    assert_eq!(offered["bundleSha256"], json!(context.bundle_sha256));
    assert_eq!(offered["humanFileVersionId"], json!(context.version_id));
    assert_eq!(offered["availableActions"], json!(["approve", "reject"]));

    sqlx::query("UPDATE approval_presentation_requests SET state='preparing' WHERE approval_id=$1")
        .bind(APPROVAL).execute(&pool).await?;
    let inbox = read(&schema, INBOX, principal()).await?;
    let preparing = row(inbox.clone(), APPROVAL);
    assert_eq!(preparing["presentationState"], "preparing");
    assert!(preparing["humanFileVersionId"].is_null());
    assert!(preparing["bundleSha256"].is_null());
    assert_eq!(preparing["availableActions"], json!([]));
    assert!(preparing["disabledReason"].is_string());
    let legacy = row(inbox, LEGACY_APPROVAL);
    assert_eq!(legacy["presentationContract"], "legacy");
    assert_eq!(legacy["presentationState"], "legacy");
    assert_eq!(legacy["availableActions"], json!(["approve", "reject"]));

    let inbox = read(&schema, INBOX, scoped(LEGACY_RUN)).await?;
    assert_eq!(inbox["approvalInbox"].as_array().unwrap().len(), 1);
    assert_eq!(inbox["approvalInbox"][0]["id"], LEGACY_APPROVAL);
    Ok(())
}

#[tokio::test]
async fn p116_completed_run_history_identifies_the_decided_version_and_legacy_gap() -> Result<()> {
    let pool = fixture().await?;
    ready(&pool).await?;
    let risk = [("score_lift_backlog".into(), "Updated risk".into())].into();
    publish(&pool, 1, "updated-risk", &risk).await?;
    let context = ready(&pool).await?;
    let schema = make_schema(pool.clone());
    let decided = resolve(&schema, &mutation(0, APPROVAL, &new_key(), Some(&context)), principal()).await;
    assert!(decided.errors.is_empty(), "{:?}", decided.errors);
    sqlx::query("INSERT INTO stage_executions(id,run_id,stage_id,label,status,started_at) VALUES ('00000000-0000-4000-8000-000000000020',$1,'legacy_gate','Legacy','completed','2026-12-10T00:00:00Z')").bind(RUN).execute(&pool).await?;
    sqlx::query("INSERT INTO approvals(id,run_id,stage_id,decision,requested_at,decided_at,comment) VALUES ('00000000-0000-4000-8000-000000000021',$1,'legacy_gate','granted','2026-12-10T00:00:00Z','2026-12-10T00:10:00Z','Historical approval')").bind(RUN).execute(&pool).await?;
    sqlx::query("UPDATE runs SET status='completed' WHERE id=$1").bind(RUN).execute(&pool).await?;
    let query = format!("{{approvalHistory(runId:\"{RUN}\"){{id decision comment presentationContract presentationState requestVersion bundleSha256 humanFileVersionId}}}}");
    let history = read(&schema, &query, principal()).await?;
    let rows = history["approvalHistory"].as_array().unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["id"], APPROVAL, "the latest decision comes first");
    assert_eq!(rows[0]["decision"], "granted");
    assert_eq!(rows[0]["presentationState"], "ready");
    assert_eq!(rows[0]["requestVersion"], 2);
    assert_eq!(rows[0]["humanFileVersionId"], json!(context.version_id));
    assert_eq!(rows[1]["presentationContract"], "legacy");
    assert!(rows[1]["humanFileVersionId"].is_null());
    assert!(rows[1]["bundleSha256"].is_null());
    let denied = schema.execute(Request::new(&query).data(scoped(LEGACY_RUN))).await;
    assert!(!denied.errors.is_empty());
    Ok(())
}

/// An approval link carries only the approval's ID. Its material has an ID of its own.
#[tokio::test]
async fn p116_one_approval_names_its_saved_version_in_the_callers_scope() -> Result<()> {
    let pool = fixture().await?;
    add_legacy_request(&pool).await?;
    let first = ready(&pool).await?;
    let schema = make_schema(pool.clone());
    let query = |id: &str| {
        format!("{{approval(approvalId:\"{id}\"){{id decision presentationContract presentationState requestVersion humanFileVersionId availableActions}}}}")
    };
    let by_approval = format!("{{humanFile(versionId:\"{APPROVAL}\"){{versionId}}}}");
    assert!(read(&schema, &by_approval, principal()).await?["humanFile"].is_null());

    let pending = read(&schema, &query(APPROVAL), principal()).await?["approval"].clone();
    assert_eq!(pending["id"], APPROVAL);
    assert_eq!(pending["humanFileVersionId"], json!(first.version_id));
    assert_eq!(pending["availableActions"], json!(["approve", "reject"]));
    let version = first.version_id.as_deref().unwrap();
    let opened = format!("{{humanFile(versionId:\"{version}\"){{versionId approvalId}}}}");
    assert_eq!(read(&schema, &opened, principal()).await?["humanFile"]["approvalId"], APPROVAL);

    sqlx::query("UPDATE approval_presentation_requests SET state='preparing' WHERE approval_id=$1")
        .bind(APPROVAL).execute(&pool).await?;
    let preparing = read(&schema, &query(APPROVAL), principal()).await?["approval"].clone();
    assert!(preparing["humanFileVersionId"].is_null(), "a version being replaced is not offered");
    assert_eq!(preparing["availableActions"], json!([]));
    sqlx::query("UPDATE approval_presentation_requests SET state='ready' WHERE approval_id=$1")
        .bind(APPROVAL).execute(&pool).await?;

    let decided = resolve(&schema, &mutation(0, APPROVAL, &new_key(), Some(&first)), principal()).await;
    assert!(decided.errors.is_empty(), "{:?}", decided.errors);
    let decided = read(&schema, &query(APPROVAL), principal()).await?["approval"].clone();
    assert_eq!(decided["decision"], "granted");
    assert_eq!(decided["humanFileVersionId"], json!(first.version_id));
    assert_eq!(decided["availableActions"], json!([]));

    let legacy = read(&schema, &query(LEGACY_APPROVAL), principal()).await?["approval"].clone();
    assert_eq!(legacy["presentationContract"], "legacy");
    assert!(legacy["humanFileVersionId"].is_null());
    for (id, reader) in [
        (APPROVAL, scoped(LEGACY_RUN)),
        (OTHER.approval, principal()),
        ("not-an-approval", principal()),
    ] {
        assert!(read(&schema, &query(id), reader).await?["approval"].is_null(), "{id}");
    }
    deny(&pool).await?;
    assert!(read(&schema, &query(APPROVAL), principal()).await?["approval"].is_null());
    Ok(())
}

#[tokio::test]
async fn p116_graphql_unavailable_continuation_is_bounded_on_every_adapter() -> Result<()> {
    let pool = fixture().await?;
    let context = ready(&pool).await?;
    sqlx::query("UPDATE runs SET catalog_snapshot_json='fixture-private-catalog' WHERE id=$1")
        .bind(RUN).execute(&pool).await?;
    let schema = make_schema(pool.clone());
    for adapter in 0..4 {
        let refused = resolve(&schema, &mutation(adapter, APPROVAL, &new_key(), Some(&context)), principal()).await;
        assert_refused(&refused, "PRESENTATION_UNAVAILABLE", &["fixture-private-catalog"])?;
    }
    assert_eq!(count(&pool, "command_journal").await?, 0);
    assert_eq!(count(&pool, "approval_presentation_decisions").await?, 0);
    Ok(())
}

#[tokio::test]
async fn p116_graphql_old_new_adapter_matrix_and_replay() -> Result<()> {
    for strict in [false, true] {
        for adapter in 0..4 {
            let pool = fixture_mode(strict).await?;
            let context = presentation::refresh_approval(&pool, APPROVAL).await?;
            assert_eq!(context.is_some(), strict);
            let schema = make_schema(pool.clone());
            // An old client omits the version. A legacy gate has none to name.
            let claimed = ContextReadback {
                request_version: 1,
                version_id: None,
                bundle_sha256: Some("a".repeat(64)),
                state: "ready".into(),
            };
            let (wrong, code) = if strict {
                (None, "PRESENTATION_CONTEXT_REQUIRED")
            } else {
                (Some(&claimed), "APPROVAL_CONTRACT_MISMATCH")
            };
            let refused = resolve(&schema, &mutation(adapter, APPROVAL, &new_key(), wrong), principal()).await;
            assert_refused(&refused, code, &[])?;
            assert_eq!(count(&pool, "command_journal").await?, 0);

            let command = mutation(adapter, APPROVAL, &new_key(), context.as_ref());
            let first = resolve(&schema, &command, principal()).await;
            assert!(first.errors.is_empty(), "adapter{adapter} strict{strict}: {:?}", first.errors);
            let retry = resolve(&schema, &command, principal()).await;
            assert!(retry.errors.is_empty(), "{:?}", retry.errors);
            assert_eq!(first.data, retry.data);
            assert_eq!(count(&pool, "command_journal").await?, 1);
        }
    }
    Ok(())
}

#[tokio::test]
async fn p116_graphql_rejects_cross_run_key_reuse() -> Result<()> {
    for adapter in 0..3 {
        let pool = fixture().await?;
        add_request(&pool, &OTHER, true).await?;
        let original = ready(&pool).await?;
        let other = presentation::refresh_approval(&pool, OTHER.approval).await?.unwrap();
        assert_eq!(other.state, "ready");
        assert_ne!(other.bundle_sha256, original.bundle_sha256);

        let schema = make_schema(pool.clone());
        let mut operator = principal();
        operator.run_scope = Some(vec![RUN.into(), OTHER.run.into()]);
        let key = new_key();
        let initial = mutation(0, APPROVAL, &key, Some(&original));
        let accepted = resolve(&schema, &initial, operator.clone()).await;
        assert!(accepted.errors.is_empty(), "{:?}", accepted.errors);
        let accepted = accepted.data.into_json()?;
        let journal = accepted["approveApproval"]["journalId"].as_str().unwrap();
        assert_eq!(accepted["approveApproval"]["approval"]["decision"], "granted");

        let changed = mutation(adapter, OTHER.approval, &key, Some(&other));
        let protected = [
            RUN,
            APPROVAL,
            journal,
            original.version_id.as_deref().unwrap(),
            original.bundle_sha256.as_deref().unwrap(),
        ];
        let conflict = resolve(&schema, &changed, operator.clone()).await;
        assert_refused(&conflict, "IDEMPOTENCY_CONFLICT", &protected)?;
        let restricted = resolve(&schema, &changed, scoped(OTHER.run)).await;
        assert_refused(&restricted, "PRESENTATION_NOT_FOUND", &protected)?;
        deny(&pool).await?;
        for command in [changed, initial] {
            let denied = resolve(&schema, &command, operator.clone()).await;
            assert_refused(&denied, "PRESENTATION_NOT_FOUND", &protected)?;
        }

        let pending: String = sqlx::query_scalar("SELECT decision FROM approvals WHERE id=$1")
            .bind(OTHER.approval).fetch_one(&pool).await?;
        assert_eq!(pending, "requested");
        let decisions: Vec<(String, String)> =
            sqlx::query_as("SELECT approval_id,journal_id FROM approval_presentation_decisions")
                .fetch_all(&pool).await?;
        assert_eq!(decisions, [(APPROVAL.to_owned(), journal.to_owned())]);
        assert_eq!(count(&pool, "command_journal").await?, 1);
    }
    Ok(())
}

#[tokio::test]
async fn p116_human_file_returns_the_exact_manifest_beside_ordinary_publications() -> Result<()> {
    let pool = fixture().await?;
    let context = ready(&pool).await?;
    let version = context.version_id.clone().unwrap();
    let saved = human::read_human_file(&pool, RUN.parse()?, &version).await?;
    let ordinary = ordinary_publication(&pool).await?;
    let schema = make_schema(pool.clone());
    let fields = "versionId title requestVersion bundleSha256";
    let query = |version: &str| format!("{{humanFiles(runId:\"{RUN}\"){{{fields}}} humanFile(versionId:\"{version}\"){{{fields} contentText manifestUtf8 manifestStreamUrl components{{componentId partId required sha256 byteLength streamUrl}}}}}}");
    let value = read(&schema, &query(&version), principal()).await?;
    let rows = value["humanFiles"].as_array().unwrap();
    assert_eq!(rows.len(), 2, "the pinned proposal is not listed again: {value}");
    let row = |id: &str| rows.iter().find(|r| r["versionId"] == id).unwrap();
    assert_eq!(row(&version)["requestVersion"], 1);
    assert_eq!(row(&version)["bundleSha256"], json!(context.bundle_sha256));
    assert!(row(&ordinary)["requestVersion"].is_null());
    assert!(row(&ordinary)["bundleSha256"].is_null());

    let file = &value["humanFile"];
    assert_eq!(file["manifestUtf8"].as_str().unwrap().as_bytes(), saved.manifest_bytes);
    assert_eq!(file["bundleSha256"], saved.summary.bundle_sha256);
    assert_eq!(file["manifestStreamUrl"], format!("/human-files/{version}/components/manifest"));
    let components = file["components"].as_array().unwrap();
    assert_eq!(components.len(), saved.manifest.parts.len());
    for (index, (component, part)) in components.iter().zip(&saved.manifest.parts).enumerate() {
        assert_eq!(component["componentId"], index.to_string());
        assert_eq!(component["partId"], part.id);
        assert_eq!(component["required"], part.required);
        assert_eq!(component["sha256"], part.sha256);
        assert_eq!(component["byteLength"], part.length);
        assert_eq!(component["streamUrl"], format!("/human-files/{version}/components/{index}"));
    }

    let value = read(&schema, &query(&ordinary), principal()).await?;
    assert_eq!(value["humanFile"]["contentText"], "ordinary text");
    assert!(value["humanFile"]["manifestUtf8"].is_null());
    assert!(value["humanFile"]["manifestStreamUrl"].is_null());
    assert!(value["humanFile"]["components"][0]["partId"].is_null());
    assert!(value["humanFile"]["components"][0]["required"].is_null());

    let mut agent = principal();
    agent.class = auth::PrincipalClass::Agent;
    for denied in [scoped(LEGACY_RUN), agent] {
        let response = schema.execute(Request::new(query(&version)).data(denied)).await;
        assert!(!serde_json::to_string(&response)?.contains(&saved.summary.bundle_sha256));
    }
    let denied = resolve(&schema, &mutation(0, APPROVAL, &new_key(), Some(&context)), scoped(LEGACY_RUN)).await;
    assert!(!denied.errors.is_empty());
    assert_eq!(count(&pool, "command_journal").await?, 0);
    Ok(())
}

async fn ordinary_publication(pool: &PgPool) -> Result<String> {
    use db::repos::{human_files as files, review_source_access::workflow_reference_at};
    let source = workflow_reference_at(pool, RUN.parse()?, "proposal_current", 1).await?;
    let mut tx = pool.begin().await?;
    let version = files::publish_tx(
        &mut tx,
        &files::Publication {
            run_id: RUN.parse()?,
            key: "ordinary",
            title: "Ordinary note",
            approval_id: None,
            audience_principal: None,
            sources: &[source.into()],
            parts: &[files::PartInput { title: "Note", mime_type: "text/plain", bytes: b"ordinary text" }],
        },
    )
    .await?;
    tx.commit().await?;
    Ok(version)
}

#[tokio::test]
async fn p116_stage_evidence_is_filtered_and_scoped() -> Result<()> {
    let pool = fixture().await?;
    for stage in [STAGE_ID, "review"] {
        sqlx::query("INSERT INTO artifacts(id,run_id,stage_id,agent_id,name,contract_id,format,file_path,provider,created_at,is_pinned) VALUES($1,$2,$3,'lead',$3,'report','report','legacy-report','fixture','2026-12-10T00:00:00Z',0)")
            .bind(new_key()).bind(RUN).bind(stage).execute(&pool).await?;
    }
    db::repos::projections::upsert_artifact_index_entry(&pool, RUN.parse()?).await?;
    let schema = make_schema(pool.clone());
    let query = |stage: &str| format!("{{artifacts(runId:\"{RUN}\"{stage}){{name stageId}}}}");
    let one = query(&format!(",stageId:\"{STAGE_ID}\""));
    let value = read(&schema, &one, principal()).await?;
    assert_eq!(value["artifacts"], json!([{"name": STAGE_ID, "stageId": STAGE_ID}]));
    let value = read(&schema, &query(""), principal()).await?;
    assert_eq!(value["artifacts"].as_array().unwrap().len(), 2, "the stage is optional: {value}");
    let denied = schema.execute(Request::new(&one).data(scoped(LEGACY_RUN))).await;
    assert!(!denied.errors.is_empty());
    Ok(())
}

#[tokio::test]
async fn p116_presentation_reads_wait_for_release_admission() -> Result<()> {
    for kind in ["humanFiles", "humanFile", "approvalInbox"] {
        let pool = fixture().await?;
        allow(&pool).await?;
        let context = ready(&pool).await?;
        db::repos::projections::rebuild_approval_inbox(&pool, RUN.parse()?).await?;
        let version = context.version_id.unwrap();
        let (query, hidden) = match kind {
            "humanFiles" => (format!("{{humanFiles(runId:\"{RUN}\"){{versionId bundleSha256}}}}"), json!([])),
            "humanFile" => (format!("{{humanFile(versionId:\"{version}\"){{manifestUtf8 bundleSha256}}}}"), json!(null)),
            _ => ("{approvalInbox{id bundleSha256 humanFileVersionId}}".into(), json!([])),
        };
        let schema = make_schema(pool.clone());
        let allowed = read(&schema, &query, principal()).await?;
        assert!(allowed.to_string().contains(&context.bundle_sha256.unwrap()), "{kind}");
        let denied = revoke_before_admission(&pool, read(&schema, &query, principal())).await??;
        assert_eq!(denied[kind], hidden, "{kind}");
    }
    Ok(())
}

#[tokio::test]
async fn p116_current_diagnostic_is_timestamped_scoped_and_reads_live_stop_state() -> Result<()> {
    let pool = fixture().await?;
    let schema = make_schema(pool.clone());
    let query = format!("{{runDiagnosticSummary(runId:\"{RUN}\"){{formedAt status pendingApprovals failedStages}}}}");
    let formed = |value: &serde_json::Value| {
        chrono::DateTime::parse_from_rfc3339(value["runDiagnosticSummary"]["formedAt"].as_str().unwrap())
    };
    let before = chrono::Utc::now();
    let first = read(&schema, &query, principal()).await?;
    assert!(formed(&first)? >= before);
    assert_eq!(first["runDiagnosticSummary"]["status"], "waiting_approval");
    assert_eq!(first["runDiagnosticSummary"]["pendingApprovals"], 1);
    assert_eq!(first["runDiagnosticSummary"]["failedStages"], 0);

    sqlx::query("UPDATE runs SET status='failed' WHERE id=$1").bind(RUN).execute(&pool).await?;
    sqlx::query("UPDATE stage_executions SET status='failed' WHERE id=$1").bind(GATE).execute(&pool).await?;
    let second = read(&schema, &query, principal()).await?;
    assert!(formed(&second)? > formed(&first)?);
    assert_eq!(second["runDiagnosticSummary"]["status"], "failed");
    assert_eq!(second["runDiagnosticSummary"]["pendingApprovals"], 0, "a terminal run waits for nobody");
    assert_eq!(second["runDiagnosticSummary"]["failedStages"], 1);

    sqlx::query("INSERT INTO stage_executions(id,run_id,stage_id,label,status,stage_type,started_at,attempt_number) SELECT $1,run_id,stage_id,'retry','completed',stage_type,'2026-12-11T00:00:00Z',attempt_number+1 FROM stage_executions WHERE id=$2")
        .bind(new_key()).bind(GATE).execute(&pool).await?;
    let retried = read(&schema, &query, principal()).await?;
    assert_eq!(retried["runDiagnosticSummary"]["failedStages"], 0, "a recovered stage is not a failure");
    let denied = schema.execute(Request::new(&query).data(scoped(LEGACY_RUN))).await;
    assert!(!denied.errors.is_empty());
    assert_eq!(count(&pool, "human_presentations").await?, 0, "a diagnostic saves nothing");
    Ok(())
}

#[tokio::test]
async fn p116_identity_queries_name_the_operator_and_the_execution_store() -> Result<()> {
    let pool = fixture().await?;
    let schema = make_schema(pool.clone());
    let query = "{operatorPrincipalId executionStoreId}";
    let value = read(&schema, query, principal()).await?;
    assert_eq!(value["operatorPrincipalId"], "test-operator");
    let store: String = sqlx::query_scalar("SELECT current_setting('chainworks.store_id')")
        .fetch_one(&pool).await?;
    assert_eq!(value["executionStoreId"], store);
    let mut agent = principal();
    agent.class = auth::PrincipalClass::Agent;
    let denied = schema.execute(Request::new(query).data(agent)).await;
    assert!(!denied.errors.is_empty());
    assert!(!serde_json::to_string(&denied)?.contains(&store));
    Ok(())
}
