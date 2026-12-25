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
    let server = Arc::new(McpServer::new(pool.clone(), handler.clone(), table.clone()));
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
    use db::repos::human_files as files;
    let owner = Recipient::Principal {
        run_id: e.run,
        principal_id: principal.id.clone(),
    };
    let peer = Recipient::Principal {
        run_id: e.run,
        principal_id: "other".into(),
    };
    assert!(files::list(&pool, &owner).await?.is_empty());
    live.replace(auth::PrincipalTable::test_fixture_graphql_query_only(
        token, "machine",
    ));
    let mut denied = get(&format!("{url}/present"));
    *denied.method_mut() = axum::http::Method::POST;
    assert_eq!(
        app.clone().oneshot(denied).await?.status(),
        StatusCode::NOT_FOUND
    );
    live.replace(table.clone());
    let mut wrong = get(&format!("{}/present", url.replace("/1/", "/2/")));
    *wrong.method_mut() = axum::http::Method::POST;
    assert_eq!(
        app.clone().oneshot(wrong).await?.status(),
        StatusCode::NOT_FOUND
    );
    assert!(files::list(&pool, &owner).await?.is_empty());
    let mut presented = Vec::new();
    for _ in 0..2 {
        let mut request = get(&format!("{url}/present"));
        *request.method_mut() = axum::http::Method::POST;
        let response = app.clone().oneshot(request).await?;
        assert_eq!(response.status(), StatusCode::OK);
        let receipt: serde_json::Value =
            serde_json::from_slice(&to_bytes(response.into_body(), 4096).await?)?;
        presented.push(receipt["version_id"].as_str().unwrap().to_string());
    }
    assert_eq!(presented[0], presented[1]);
    let version = &presented[0];
    let entries = files::list(&pool, &owner).await?;
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].version_id, *version);
    assert!(files::list(&pool, &peer).await?.is_empty());
    assert!(files::stream(&pool, &peer, version, "0").await?.is_none());
    let mut part = files::stream(&pool, &owner, version, "0").await?.unwrap();
    let mut delivered = Vec::new();
    while let Some(bytes) = part.next_chunk().await? {
        delivered.extend(bytes);
    }
    assert_eq!(delivered, data);
    Box::pin(check_presented_download(
        pool.clone(),
        handler,
        table.clone(),
        live.clone(),
        token,
        version,
        &data,
    ))
    .await?;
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

// Exercise the actual human component endpoint, including the internal GraphQL
// selection of the same version produced through MCP.
async fn check_presented_download(
    pool: PgPool,
    handler: Arc<CommandHandler>,
    table: auth::PrincipalTable,
    live: auth::LivePrincipalSource,
    token: &str,
    version: &str,
    expected: &[u8],
) -> Result<()> {
    use engine::lifecycle_reporter::LifecycleReporter;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let events = event_bus::new_bus(16);
    let reporter = LifecycleReporter::new(0, "test-sha", events.clone());
    let schema = graphql_server::schema::build_schema(
        pool,
        handler,
        events,
        table.clone(),
        reporter.clone(),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let service = tokio::spawn(
        graphql_server::server::serve_with_listener_until_with_live_principal_source(
            schema,
            listener,
            axum::Router::new(),
            table.clone(),
            live.clone(),
            reporter,
            async move {
                let _ = stopped.await;
            },
        ),
    );
    for authorized in [true, false] {
        if !authorized {
            live.replace(auth::PrincipalTable::test_fixture_with_class(
                token,
                "other",
                auth::PrincipalClass::Operator,
            ));
        }
        let mut sock = tokio::net::TcpStream::connect(addr).await?;
        let request=format!("GET /human-files/{version}/components/0 HTTP/1.1\r\nHost: {addr}\r\nAuthorization: Bearer {token}\r\nConnection: close\r\n\r\n");
        sock.write_all(request.as_bytes()).await?;
        let mut raw = Vec::new();
        tokio::time::timeout(
            Duration::from_secs(8),
            sock.take((expected.len() + 8192) as u64)
                .read_to_end(&mut raw),
        )
        .await??;
        let offset = raw
            .windows(4)
            .position(|w| w == b"\r\n\r\n")
            .expect("HTTP header")
            + 4;
        if authorized {
            assert!(raw.starts_with(b"HTTP/1.1 200 "));
            assert!(raw[offset..] == *expected);
        } else {
            assert!(raw.starts_with(b"HTTP/1.1 404 "));
            assert!(raw[offset..].is_empty());
        }
    }
    live.replace(table);
    let _ = stop.send(());
    service.await??;
    Ok(())
}
