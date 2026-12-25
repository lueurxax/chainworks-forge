mod mixed_ui;
mod publication_fixture {
    include!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../db/tests/support/human_publication.rs"
    ));
}
use super::*;

#[tokio::test]
async fn human_files_http_boundary_rechecks_live_principal_before_content_headers() {
    use crate::human_files::header_release_test_hook::{self, Pause};
    use db::repos::human_files as files;
    use std::{sync::Arc, time::Duration};

    let pool = test_pool().await;
    let run = RunId::new();
    let idea = IdeaId::new();
    ideas::insert(&pool, &make_idea(idea)).await.unwrap();
    runs::insert(&pool, &make_run(run, idea)).await.unwrap();
    let source = publication_fixture::accepted_source(&pool, run).await.unwrap();
    let mut tx = pool.begin().await.unwrap();
    let version = files::publish_tx(&mut tx, &files::Publication {
        run_id: run,
        key: "live-header-receipt",
        title: "Private component",
        approval_id: None,
        audience_principal: None,
        sources: &[source],
        parts: &[files::PartInput {
            title: "Private audio",
            mime_type: "audio/mpeg",
            bytes: b"private component bytes",
        }],
    }).await.unwrap();
    tx.commit().await.unwrap();

    let token = "header-token-xxxxxxxxxxxxxxxxxxx";
    let principal = |scoped_run: RunId, allow_queries: bool| {
        secure_principal_table(&serde_json::json!({"schema_version":3,"principals":[{
            "id":"header-operator", "token":token, "class":"operator",
            "surface_policies":{"graphql":{"allow_queries":allow_queries}},
            "run_scope":[scoped_run.to_string()]
        }]}).to_string())
    };
    for change in ["disabled", "run_scope", "surface_policy"] {
        let table = principal(run, true);
        let live = auth::LivePrincipalSource::new(table.clone());
        let schema = crate::schema::build_schema(pool.clone(), make_command_handler(pool.clone()),
            event_bus::new_bus(8), table.clone(), test_reporter());
        let app = build_router_with_live_principal_source(schema, Router::new(), table,
            live.clone(), test_reporter());
        let request = Request::builder()
            .uri(format!("/human-files/{version}/components/0"))
            .header("authorization", format!("Bearer {token}"))
            .body(Body::empty()).unwrap();
        let pause = Arc::new(Pause::default());
        let after_verification = async {
            tokio::time::timeout(Duration::from_secs(15), pause.reached.notified())
                .await.expect("request must reach verified stream before changing principal");
            live.replace(match change {
                "disabled" => auth::PrincipalTable::test_fixture_disabled_token(token, "header-operator"),
                "run_scope" => principal(RunId::new(), true),
                "surface_policy" => principal(run, false),
                _ => unreachable!(),
            });
            pause.proceed.notify_one();
        };
        let (response, ()) = tokio::join!(
            header_release_test_hook::scope(pause.clone(), app.clone().oneshot(request)),
            after_verification,
        );
        let response = response.unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND, "{change}");
        assert!(response.headers().get("content-length")
            .is_none_or(|value| value == "0"), "{change}");
        assert!(response.headers().get("content-type")
            .is_none_or(|value| value != "audio/mpeg"), "{change}");
        assert!(response.headers().get("content-disposition").is_none(), "{change}");
        let bytes = to_bytes(response.into_body(), 65536).await.unwrap();
        assert!(bytes.is_empty(), "{change}");
        live.replace(principal(run, true));
        let fresh = app.oneshot(Request::builder()
            .uri(format!("/human-files/{version}/components/0"))
            .header("authorization", format!("Bearer {token}"))
            .body(Body::empty()).unwrap()).await.unwrap();
        assert_eq!(fresh.status(), StatusCode::OK, "fresh {change}");
        assert_eq!(&to_bytes(fresh.into_body(), 65536).await.unwrap()[..],
            b"private component bytes", "fresh {change}");
    }
}

#[tokio::test]
async fn human_files_http_boundary_lists_metadata_and_authenticates_known_part_routes() {
    let pool = test_pool().await;
    let run = RunId::new();
    let idea = IdeaId::new();
    ideas::insert(&pool, &make_idea(idea)).await.unwrap();
    runs::insert(&pool, &make_run(run, idea)).await.unwrap();
    let table = auth::PrincipalTable::test_fixture();
    let schema = crate::schema::build_schema(
        pool.clone(),
        make_command_handler(pool),
        event_bus::new_bus(8),
        table.clone(),
        test_reporter(),
    );
    let app = build_router(schema, Router::new(), table, test_reporter());
    let query = serde_json::json!({"query": format!("{{ humanFiles(runId: \"{run}\") {{ versionId title publishedAt approvalId mimeType sha256 byteLength }} }}")});
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/graphql")
                .header("authorization", "Bearer test-token-xxxxxxxxxxxxxxxxxxxxx")
                .header("content-type", "application/json")
                .body(Body::from(query.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let bytes = to_bytes(response.into_body(), 65536).await.unwrap();
    let json: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(json["data"]["humanFiles"], serde_json::json!([]), "{json}");
    let response = app
        .oneshot(
            Request::builder()
                .uri("/human-files/known/components/0")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn human_files_http_boundary_separates_reports_and_downloads_only_the_selected_part() {
    use db::repos::human_files as files;
    let pool = test_pool().await;
    let run = RunId::new();
    let idea = IdeaId::new();
    ideas::insert(&pool, &make_idea(idea)).await.unwrap();
    runs::insert(&pool, &make_run(run, idea)).await.unwrap();
    let source = publication_fixture::accepted_source(&pool, run)
        .await
        .unwrap();
    let mut tx = pool.begin().await.unwrap();
    let version = files::publish_tx(
        &mut tx,
        &files::Publication {
            run_id: run,
            key: "present",
            title: "Evidence",
            approval_id: None,
            audience_principal: None,
            sources: &[source],
            parts: &[
                files::PartInput {
                    title: "Note",
                    mime_type: "text/plain",
                    bytes: b"notice",
                },
                files::PartInput {
                    title: "Audio",
                    mime_type: "audio/mpeg",
                    bytes: b"selected audio",
                },
            ],
        },
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
    for (format, name) in [("report", "Final report"), ("json", "Internal")] {
        let id = uuid::Uuid::new_v4().to_string();
        sqlx::query("INSERT INTO artifacts(id,run_id,stage_id,agent_id,name,contract_id,format,file_path,provider,created_at,is_pinned) VALUES($1,$2,'end','lead',$3,'contract',$4,'/unused','fixture','2026-12-10T00:00:00Z',0)").bind(&id).bind(run.to_string()).bind(name).bind(format).execute(&pool).await.unwrap();
    }
    db::repos::projections::upsert_artifact_index_entry(&pool, run)
        .await
        .unwrap();
    let token = "test-token-xxxxxxxxxxxxxxxxxxxxx";
    let foreign = "other-token-xxxxxxxxxxxxxxxxxxxx";
    let table=secure_principal_table(&serde_json::json!({"schema_version":3,"principals":[
            {"id":"operator","token":token,"class":"operator","surface_policies":{"graphql":{"allow_queries":true}},"run_scope":[run.to_string()]},
            {"id":"foreign","token":foreign,"class":"operator","surface_policies":{"graphql":{"allow_queries":true}},"run_scope":[RunId::new().to_string()]}
        ]}).to_string());
    let schema = crate::schema::build_schema(
        pool.clone(),
        make_command_handler(pool.clone()),
        event_bus::new_bus(8),
        table.clone(),
        test_reporter(),
    );
    let live = auth::LivePrincipalSource::new(table.clone());
    let app = build_router_with_live_principal_source(
        schema,
        Router::new(),
        table,
        live.clone(),
        test_reporter(),
    );
    let query = serde_json::json!({"query":format!("{{ humanFile(versionId: \"{version}\") {{ versionId contentText components {{ title streamUrl }} }} reportMetadata(runId: \"{run}\") {{ name payloadAvailabilityState }} }}")});
    let post = |bearer: &str| {
        Request::builder()
            .method("POST")
            .uri("/graphql")
            .header("authorization", format!("Bearer {bearer}"))
            .header("content-type", "application/json")
            .body(Body::from(query.to_string()))
            .unwrap()
    };
    let json = |bytes: &[u8]| serde_json::from_slice::<serde_json::Value>(bytes).unwrap();
    let result = app.clone().oneshot(post(token)).await.unwrap();
    let resp = json(&to_bytes(result.into_body(), 65536).await.unwrap());
    assert_eq!(
        resp["data"]["reportMetadata"],
        serde_json::json!([{"name":"Final report","payloadAvailabilityState":"metadata_only"}]),
        "{resp}"
    );
    assert!(resp["data"]["humanFile"]["contentText"].is_null());
    let path = resp["data"]["humanFile"]["components"][1]["streamUrl"]
        .as_str()
        .unwrap();
    let get = |bearer: &str| {
        Request::builder()
            .uri(path)
            .header("authorization", format!("Bearer {bearer}"))
            .body(Body::empty())
            .unwrap()
    };
    let part = app.clone().oneshot(get(token)).await.unwrap();
    assert_eq!(part.status(), StatusCode::OK);
    assert_eq!(part.headers()["content-type"], "audio/mpeg");
    assert_eq!(
        &to_bytes(part.into_body(), 65536).await.unwrap()[..],
        b"selected audio"
    );
    let denied = app.clone().oneshot(post(foreign)).await.unwrap();
    let resp = json(&to_bytes(denied.into_body(), 65536).await.unwrap());
    assert!(resp["data"]["humanFile"].is_null());
    assert_eq!(
        app.clone().oneshot(get(foreign)).await.unwrap().status(),
        StatusCode::NOT_FOUND
    );
    let revoking = app.clone().oneshot(get(token)).await.unwrap();
    live.replace(auth::PrincipalTable::test_fixture_disabled_token(
        token, "operator",
    ));
    assert_eq!(
        app.oneshot(get(token)).await.unwrap().status(),
        StatusCode::UNAUTHORIZED
    );
    assert!(
        to_bytes(revoking.into_body(), 65536).await.is_err(),
        "revocation before byte delivery must terminate the open stream"
    );
}

// matrix_row: p081.ui_operator.graphql_query.read
// Report metadata must respect the same source visibility as an artifact read.
#[tokio::test]
async fn human_files_http_boundary_reports_hide_denials_and_surface_receipt_outage() {
    let pool = test_pool().await;
    let run = RunId::new();
    let idea = IdeaId::new();
    ideas::insert(&pool, &make_idea(idea)).await.unwrap();
    runs::insert(&pool, &make_run(run, idea)).await.unwrap();
    for (name, path) in [("Visible report", "legacy-report"), ("Hidden report", "chainworks://missing")] {
        sqlx::query("INSERT INTO artifacts(id,run_id,stage_id,agent_id,name,contract_id,format,file_path,provider,created_at,is_pinned) VALUES($1,$2,'end','lead',$3,'report','report',$4,'fixture','2026-12-10T00:00:00Z',0)")
            .bind(uuid::Uuid::new_v4().to_string()).bind(run.to_string()).bind(name).bind(path)
            .execute(&pool).await.unwrap();
    }
    db::repos::projections::upsert_artifact_index_entry(&pool, run).await.unwrap();
    let table = auth::PrincipalTable::test_fixture();
    let schema = crate::schema::build_schema(pool.clone(), make_command_handler(pool.clone()),
        event_bus::new_bus(8), table.clone(), test_reporter());
    let app = build_router(schema, Router::new(), table, test_reporter());
    let query = || async {
        let request = Request::builder().method("POST").uri("/graphql")
            .header("authorization", "Bearer test-token-xxxxxxxxxxxxxxxxxxxxx")
            .header("content-type", "application/json")
            .body(Body::from(serde_json::json!({"query": format!("{{ reportMetadata(runId: \"{run}\") {{ name }} }}")}).to_string())).unwrap();
        let response = app.clone().oneshot(request).await.unwrap();
        serde_json::from_slice::<serde_json::Value>(&to_bytes(response.into_body(),65536).await.unwrap()).unwrap()
    };
    let allowed = query().await;
    assert_eq!(allowed["data"]["reportMetadata"], serde_json::json!([{"name":"Visible report"}]), "{allowed}");
    let test_receipt_outage=crate::pg_fixture::WriteProbe::install(&pool,"principal_release_admissions","INSERT",
        "true","RAISE EXCEPTION 'fixture write outage'").await.unwrap();
    let outage = query().await;
    assert_eq!(outage["errors"][0]["message"], "material_unavailable", "{outage}");
    assert!(outage["data"]["reportMetadata"].is_null());
    test_receipt_outage.remove().await.unwrap();
    assert_eq!(query().await, allowed);
}

#[tokio::test]
async fn human_files_http_boundary_diagnostic_requires_bound_producer_and_fresh_policy(
) -> anyhow::Result<()> {
    use crate::review_context::{admit_artifact, authorize_artifact};
    use db::repos::{review_source_access as access, workflow_outputs};
    use domain::artifact::{Artifact, ArtifactFormat};
    use domain::ids::{AgentExecutionId, ArtifactId, StageExecutionId};
    let pool = test_pool().await;
    let idea = IdeaId::new();
    let run = RunId::new();
    ideas::insert(&pool, &make_idea(idea)).await?;
    runs::insert(&pool, &make_run(run, idea)).await?;
    let stage = StageExecutionId::new();
    let execution = AgentExecutionId::new();
    sqlx::query("INSERT INTO stage_executions(id,run_id,stage_id,label,status,started_at) VALUES ($1,$2,'author','author','failed','now')")
        .bind(stage.to_string()).bind(run.to_string()).execute(&pool).await?;
    sqlx::query("INSERT INTO agent_executions(id,stage_execution_id,agent_id,provider,started_at,status) VALUES ($1,$2,'writer','fixture','now','failed')")
        .bind(execution.to_string()).bind(stage.to_string()).execute(&pool).await?;
    let mut row = Artifact {
        id: ArtifactId::new(),
        run_id: run,
        stage_id: "author".into(),
        agent_id: "writer".into(),
        name: "validation_failure_writer".into(),
        contract_id: "validation_failure_record".into(),
        format: ArtifactFormat::Json,
        file_path: String::new(),
        checksum_sha256: None,
        size_bytes: None,
        provider: "fixture".into(),
        model: None,
        created_at: chrono::Utc::now(),
        is_pinned: false,
        report_kind: Some("validation_failure".into()),
        report_version: Some(1),
        agent_execution_id: Some(execution.to_string()),
    };
    workflow_outputs::store_diagnostic(&pool, &mut row, "{}".into()).await?;
    let operator = auth::Principal::new("reader", auth::PrincipalClass::Operator);
    let id = row.id.to_string();
    let capture = || {
        authorize_artifact(
            &pool,
            run,
            &id,
            &row.name,
            &row.file_path,
            row.checksum_sha256.as_deref(),
            &operator,
        )
    };
    let read = capture().await?;
    admit_artifact(&pool, &read).await?;
    assert!(authorize_artifact(
        &pool,
        run,
        &id,
        &row.name,
        &row.file_path,
        Some("incorrect"),
        &operator
    )
    .await
    .is_err());
    let alien = ArtifactId::new().to_string();
    assert!(authorize_artifact(
        &pool,
        run,
        &alien,
        &row.name,
        &row.file_path,
        row.checksum_sha256.as_deref(),
        &operator
    )
    .await
    .is_err());
    let mut peer = operator.clone();
    peer.run_scope = Some(vec![RunId::new().to_string()]);
    assert!(authorize_artifact(
        &pool,
        run,
        &id,
        &row.name,
        &row.file_path,
        row.checksum_sha256.as_deref(),
        &peer
    )
    .await
    .is_err());
    let version = access::configure(&pool, run, 0, &[]).await?;
    assert!(admit_artifact(&pool, &read).await.is_err());
    let fresh = capture().await?;
    admit_artifact(&pool, &fresh).await?;
    access::configure(
        &pool,
        run,
        version,
        &[access::PolicyRule {
            recipient: access::Recipient::Principal {
                run_id: run,
                principal_id: operator.id.clone(),
            },
            source_name: "original".into(),
            allowed: false,
        }],
    )
    .await?;
    assert!(admit_artifact(&pool, &fresh).await.is_err());
    assert!(capture().await.is_err());
    Ok(())
}
