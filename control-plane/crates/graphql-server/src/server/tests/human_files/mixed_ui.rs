//! Opt-in remote XCUITest fixture. No user database or daemon configuration.
use super::*;
use anyhow::{ensure, Context, Result};
use axum::routing::post;
use db::repos::{
    human_files::{self as files, PartInput, Publication},
    review_source_access::{self, PolicyRule, Recipient},
    workflow_outputs::{self, CommitOutputs},
};
use serde_json::Value;
use sqlx::PgPool;
use std::{collections::BTreeMap, path::PathBuf};
use tokio::sync::Mutex;

const EXPLAIN_LIST: &str = concat!(
    "EXPLAIN (ANALYZE,FORMAT JSON) ",
    include_str!("../../../../../db/src/repos/human_files/list.sql")
);

async fn verify_list(
    pool: &PgPool,
    run: RunId,
    operator: &Recipient,
    versions: &[String],
    machines: usize,
) -> Result<usize> {
    let rows = files::list(pool, operator).await?;
    ensure!(rows.len() == 2 && rows.iter().all(|r| versions.contains(&r.version_id)));
    let mut conn = pool.acquire().await?;
    sqlx::query("ANALYZE public.publication_guards")
        .execute(&mut *conn)
        .await?;
    let plan: Value = sqlx::query_scalar(EXPLAIN_LIST)
        .bind(run.to_string())
        .bind("operator")
        .fetch_one(&mut *conn)
        .await?;
    let root = &plan[0]["Plan"];
    let visits = crate::pg_fixture::plan_visits(root);
    ensure!(
        root["Actual Rows"] == rows.len()
            && visits > 0
            && root.to_string().contains("human_file_publications_page"),
        "{plan}"
    );
    println!("P117 UI run={run} machine_outputs={machines} PostgreSQL visits={visits} plan={plan}");
    Ok(visits)
}

// Exercise run isolation with the same principal on both sides. A one-run
// store can fit all publication guards in a few pages even with 1,000 machine
// outputs, which PostgreSQL stores separately. Use the planner's real choice.
async fn publish_other_runs(pool: &PgPool) -> Result<()> {
    for _ in 0..8 {
        let run = RunId::new();
        let idea = IdeaId::new();
        ideas::insert(pool, &make_idea(idea)).await?;
        runs::insert(pool, &make_run(run, idea)).await?;
        let source = publication_fixture::accepted_source(pool, run).await?;
        let mut tx = pool.begin().await?;
        files::publish_tx(
            &mut tx,
            &Publication {
                run_id: run,
                key: "Presented proposal",
                title: "Another run",
                approval_id: None,
                audience_principal: Some("operator"),
                sources: &[source],
                parts: &[PartInput {
                    title: "Another run",
                    mime_type: "text/plain",
                    bytes: b"Unrelated revision",
                }],
            },
        )
        .await?;
        tx.commit().await?;
    }
    Ok(())
}

#[tokio::test]
#[ignore = "requires a paired remote XCUITest through proposal-117-ui"]
async fn p117_mixed_files_ui_session() -> Result<()> {
    let control = PathBuf::from(std::env::var("CHAINWORKS_P117_UI_CONTROL")?);
    ensure!(control.is_dir() && !control.join("ready").exists());
    let pool = crate::pg_fixture::registered("").await?;
    publish_other_runs(&pool).await?;
    let run = RunId::new();
    let idea = IdeaId::new();
    ideas::insert(&pool, &make_idea(idea)).await?;
    runs::insert(&pool, &make_run(run, idea)).await?;
    let source = publication_fixture::accepted_source(&pool, run).await?;
    let mut tx = pool.begin().await?;
    let mut versions = vec![];
    for (title, body) in [
        ("Presented proposal", "Accepted revision 7"),
        ("Later decision", "withdrawn"),
    ] {
        versions.push(
            files::publish_tx(
                &mut tx,
                &Publication {
                    run_id: run,
                    key: title,
                    title,
                    approval_id: None,
                    audience_principal: Some("operator"),
                    sources: std::slice::from_ref(&source),
                    parts: &[PartInput {
                        title,
                        mime_type: "text/plain",
                        bytes: body.as_bytes(),
                    }],
                },
            )
            .await?,
        );
    }
    tx.commit().await?;
    let operator = Recipient::Principal {
        run_id: run,
        principal_id: "operator".into(),
    };
    let outsider = Recipient::Principal {
        run_id: run,
        principal_id: "other".into(),
    };
    ensure!(files::list(&pool, &outsider).await?.is_empty());
    ensure!(files::open(&pool, &outsider, &versions[0], true)
        .await?
        .is_none());
    ensure!(files::stream(&pool, &outsider, &versions[0], "0")
        .await?
        .is_none());
    let stage: String = sqlx::query_scalar("SELECT id FROM stage_executions WHERE run_id=$1")
        .bind(run.to_string())
        .fetch_one(&pool)
        .await?;
    let mut base = 1;
    let mut baseline = None;
    // The accepted source itself is one machine record.
    for range in [1..100, 100..1000] {
        let count = range.end;
        let batch: BTreeMap<_, _> = range
            .map(|i| (format!("machine_{i}"), format!("body {i}")))
            .collect();
        base = workflow_outputs::commit(
            &pool,
            &CommitOutputs {
                run_id: run,
                stage_execution_id: &stage,
                agent_execution_id: None,
                expected_generation: base,
                idempotency_key: &format!("mixed-{count}"),
                inputs: &[],
                outputs: &batch,
            },
        )
        .await?;
        let actual: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM workflow_output_versions WHERE run_id=$1")
                .bind(run.to_string())
                .fetch_one(&pool)
                .await?;
        ensure!(actual == count as i64);
        let visits = verify_list(&pool, run, &operator, &versions, count).await?;
        ensure!(*baseline.get_or_insert(visits) == visits, "list cost changed");
        if count == 100 {
            serve_ui(&control, &pool, run, &versions).await?;
        }
    }
    Ok(())
}

async fn serve_ui(
    control: &std::path::Path,
    pool: &PgPool,
    run: RunId,
    versions: &[String],
) -> Result<()> {
    let table = secure_principal_table(
        &serde_json::json!({"schema_version":3,"principals":[
            {"id":"operator","token":"test-token-xxxxxxxxxxxxxxxxxxxxx","class":"operator",
              "surface_policies":{"graphql":{"allow_queries":true}},
              "run_scope":[run.to_string()]}
        ]})
        .to_string(),
    );
    let schema = crate::schema::build_schema(
        pool.clone(),
        make_command_handler(pool.clone()),
        event_bus::new_bus(8),
        table.clone(),
        test_reporter(),
    );
    let app = build_router(schema, Router::new(), table, test_reporter());
    let calls = Arc::new(Mutex::new(Vec::new()));
    let received = calls.clone();
    let expected = versions.to_vec();
    let policy = pool.clone();
    let gate = Router::new().route(
        "/graphql",
        post(move |request: Request<Body>| {
            let calls = received.clone();
            let db = policy.clone();
            let app = app.clone();
            let versions = expected.clone();
            async move {
                let (parts, body) = request.into_parts();
                let Ok(bytes) = to_bytes(body, 65536).await else {
                    return StatusCode::BAD_REQUEST.into_response();
                };
                let Ok(payload) = serde_json::from_slice::<Value>(&bytes) else {
                    return StatusCode::BAD_REQUEST.into_response();
                };
                let name = payload["operationName"].as_str().unwrap_or_default();
                let document = payload["query"].as_str().unwrap_or_default();
                let vars = &payload["variables"];
                let mut observed = calls.lock().await;
                let position = observed.len();
                observed.push(name.to_string());
                let matches = match position {
                    0 => {
                        name == "P116HumanFiles"
                            && vars["runId"] == run.to_string()
                            && document.contains("humanFiles(")
                            && !document.contains("contentText")
                            && !document.contains("components")
                            && !document.contains("artifacts(")
                    }
                    1 | 2 => {
                        name == "P116HumanFile"
                            && vars["versionId"] == versions[position - 1]
                            && document.contains("humanFile(")
                            && document.contains("contentText")
                    }
                    _ => false,
                };
                if !matches {
                    observed.push("invalid".to_owned());
                    return StatusCode::BAD_REQUEST.into_response();
                }
                println!("P117 UI request={position} operation={name} variables={vars}");
                drop(observed);
                if position == 2 {
                    let reader = Recipient::Principal {
                        run_id: run,
                        principal_id: "operator".into(),
                    };
                    let rule = PolicyRule {
                        recipient: reader,
                        source_name: "presentation_source".into(),
                        allowed: false,
                    };
                    if review_source_access::configure(&db, run, 0, &[rule])
                        .await
                        .is_err()
                    {
                        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
                    }
                }
                let response = app
                    .oneshot(Request::from_parts(parts, Body::from(bytes)))
                    .await
                    .unwrap();
                let (header, body) = response.into_parts();
                let Ok(bytes) = to_bytes(body, 65536).await else {
                    calls.lock().await.push("missing response".into());
                    return StatusCode::BAD_GATEWAY.into_response();
                };
                let wire = serde_json::from_slice::<Value>(&bytes).unwrap_or_default();
                let data = &wire["data"];
                let valid = header.status == StatusCode::OK
                    && wire.get("errors").is_none()
                    && match position {
                        0 => data["humanFiles"].as_array().is_some_and(|rows| {
                            rows.len() == 2
                                && versions.iter().all(|id| {
                                    rows.iter().any(|r| {
                                        r["versionId"] == id.as_str()
                                            && r.get("contentText").is_none()
                                            && r.get("components").is_none()
                                    })
                                })
                        }),
                        1 => {
                            data["humanFile"]["versionId"] == versions[0]
                                && data["humanFile"]["contentText"] == "Accepted revision 7"
                                && data["humanFile"]["components"][0]["sha256"]
                                    == db::evidence_spool::sha256_hex(b"Accepted revision 7")
                        }
                        2 => data.get("humanFile") == Some(&Value::Null),
                        _ => false,
                    };
                println!(
                    "P117 UI response={position} http={} verified={valid}",
                    header.status
                );
                if !valid {
                    calls.lock().await.push("unexpected response".into());
                }
                axum::response::Response::from_parts(header, Body::from(bytes))
            }
        }),
    );
    let socket = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let port = socket.local_addr()?.port();
    std::fs::write(control.join("starting"), format!("{port} {run}\n"))?;
    std::fs::rename(control.join("starting"), control.join("ready"))?;
    let stop = control.join("stop");
    tokio::time::timeout(Duration::from_secs(480), async move {
        axum::serve(socket, gate)
            .with_graceful_shutdown(async move {
                while !stop.exists() {
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
            })
            .await
    })
    .await
    .context("remote UI did not finish")??;
    ensure!(*calls.lock().await == ["P116HumanFiles", "P116HumanFile", "P116HumanFile"]);
    let reader = Recipient::Principal {
        run_id: run,
        principal_id: "operator".into(),
    };
    ensure!(files::list(pool, &reader).await?.is_empty());
    ensure!(files::stream(pool, &reader, &versions[1], "0")
        .await?
        .is_none());
    // Restore only the synthetic reader in this test's disposable store.
    review_source_access::configure(
        pool,
        run,
        1,
        &[PolicyRule {
            recipient: reader,
            source_name: "presentation_source".into(),
            allowed: true,
        }],
    )
    .await?;
    println!(
        "P117 UI run={run} listed=2 selected={} denied={}",
        versions[0], versions[1]
    );
    Ok(())
}
