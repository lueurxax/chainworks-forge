use super::*;
use anyhow::Result;
use axum::body::to_bytes;
use axum::http::Request;
use db::repos::workflow_outputs;
use domain::ids::IdeaId;
use engine::{command_handler::CommandHandler, event_bus, work_queue::WorkQueue};
use futures_util::StreamExt;
use serde_json::json;
use sqlx::PgPool;
use tower::ServiceExt;

include!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../db/tests/support/workflow_execution.rs"
));

#[tokio::test]
async fn p117_proof_http_requires_live_capabilities_and_pinned_source() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let pool = crate::pg_fixture::open(&format!(
        "{}/proof.db",
        dir.path().display()
    ))
    .await?;
    db::writer::register_shared_writer(&pool, Arc::new(db::writer::DbWriter::new(pool.clone())))
        .await?;
    let e = Execution::proof_producer(&pool).await?;
    let handler = Arc::new(CommandHandler::new(
        pool.clone(),
        event_bus::new_bus(8),
        WorkQueue::new(pool.clone()),
    ));
    let token = "test-token-xxxxxxxxxxxxxxxxxxxxx";
    let table = auth::PrincipalTable::test_fixture_with_class(
        token,
        "machine",
        auth::PrincipalClass::Operator,
    );
    let server = Arc::new(McpServer::new(pool.clone(), handler, table.clone()));
    let live = server.live_principal_source();
    let app = crate::http::routes(server);
    let data = Bytes::from(vec![0xfe; 524_311]);
    let hash = db::evidence_spool::sha256_hex(&data);
    let target = format!(
        "/mcp/runs/{}/workflow-proofs/{}/{}/0/a/{}",
        e.run, e.stage, e.agent, hash
    );
    let url = format!("/mcp/runs/{}/workflow-outputs/1/a/proofs/{}", e.run, hash);
    let get = |url: &str| {
        Request::get(url)
            .header("Authorization", format!("Bearer {token}"))
            .body(Body::empty())
            .unwrap()
    };
    let put = |bytes: Bytes| {
        Request::put(&target)
            .header("Authorization", format!("Bearer {token}"))
            .header("Content-Length", bytes.len())
            .body(Body::from(bytes))
            .unwrap()
    };
    let res = app
        .clone()
        .oneshot(Request::put(&target).body(Body::empty())?)
        .await?;
    assert_eq!(res.status(), StatusCode::UNAUTHORIZED);
    live.replace(auth::PrincipalTable::test_fixture_graphql_query_only(
        token, "machine",
    ));
    assert_eq!(
        app.clone().oneshot(put(data.clone())).await?.status(),
        StatusCode::NOT_FOUND
    );
    live.replace(table.clone());
    assert_eq!(
        app.clone()
            .oneshot(put(Bytes::from_static(b"bad")))
            .await?
            .status(),
        StatusCode::BAD_REQUEST
    );
    let res = app.clone().oneshot(put(data.clone())).await?;
    assert_eq!(res.status(), StatusCode::OK);
    let uploaded: serde_json::Value =
        serde_json::from_slice(&to_bytes(res.into_body(), 4096).await?)?;
    assert_eq!(
        app.clone().oneshot(get(&url)).await?.status(),
        StatusCode::NOT_FOUND
    );
    let principal = live.resolve_bearer(token)?;
    let args = json!({"run_id":e.run,"stage_execution_id":e.stage,"agent_execution_id":e.agent,
        "expected_generation":0,"idempotency_key":"publish","outputs":{"a":uploaded["output"]}});
    crate::tools::workflow_outputs::submit(&pool, args, &principal).await?;
    let submission = workflow_outputs::read_submission(&pool, e.run, &e.stage, &e.agent)
        .await?
        .unwrap();
    let req = workflow_outputs::CommitOutputs {
        run_id: e.run,
        stage_execution_id: &e.stage,
        agent_execution_id: Some(&e.agent),
        expected_generation: 0,
        idempotency_key: "settled",
        inputs: &[],
        outputs: &submission.outputs,
    };
    assert_eq!(workflow_outputs::commit(&pool, &req).await?, 1);
    let resource =
        crate::tools::workflow_outputs::read(&pool, &e.run.to_string(), "latest/a", &principal)
            .await?;
    assert_eq!(resource["proof"]["stream_url"], url);
    assert_eq!(resource["proof"]["sha256"], hash);
    assert_eq!(resource["proof"]["byte_length"], data.len());
    for bad in [
        url.replace("/1/", "/2/"),
        url.replace("/a/", "/b/"),
        url.replace(&e.run.to_string(), &RunId::new().to_string()),
        url.replace(&hash, &"b".repeat(64)),
    ] {
        assert_eq!(
            app.clone().oneshot(get(&bad)).await?.status(),
            StatusCode::NOT_FOUND
        );
    }
    let res = app.clone().oneshot(get(&url)).await?;
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(
        res.headers()[header::CONTENT_LENGTH],
        data.len().to_string()
    );
    assert_eq!(to_bytes(res.into_body(), data.len()).await?, data);
    let mut stream = app
        .clone()
        .oneshot(get(&url))
        .await?
        .into_body()
        .into_data_stream();
    assert!(stream.next().await.unwrap()?.len() < data.len());
    live.replace(auth::PrincipalTable::test_fixture_disabled_token(
        token, "machine",
    ));
    assert!(stream.next().await.unwrap().is_err());
    assert_eq!(
        app.oneshot(get(&url)).await?.status(),
        StatusCode::UNAUTHORIZED
    );
    Ok(())
}
