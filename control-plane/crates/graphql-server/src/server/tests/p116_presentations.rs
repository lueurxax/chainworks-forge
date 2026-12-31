//! P116 over HTTP: the exact saved bytes, and no byte after access ends.
#[path = "../../../../engine/tests/support/p116.rs"]
mod fixture;
#[path = "../../../tests/support/p116_release.rs"]
mod release;

use super::*;
use db::repos::human_presentations::{self as human, approvals as presentation};
use fixture::{fixture, publish, APPROVAL, RUN};
use release::{allow, revoke_before_admission};

#[tokio::test]
async fn p116_http_streams_the_exact_manifest_and_rechecks_access_per_chunk() -> anyhow::Result<()> {
    let pool = fixture().await?;
    allow(&pool).await?;
    // Large enough for the review text to need a second chunk.
    let risk = [("score_lift_backlog".into(), "x".repeat(70 * 1024))].into();
    publish(&pool, 1, "large-risk", &risk).await?;
    let version = presentation::refresh_approval(&pool, APPROVAL)
        .await?
        .and_then(|context| context.version_id)
        .unwrap();
    let saved = human::read_human_file(&pool, RUN.parse()?, &version).await?;
    let table = auth::PrincipalTable::test_fixture();
    let schema = crate::schema::build_schema(pool.clone(), make_command_handler(pool.clone()),
        event_bus::new_bus(8), table.clone(), test_reporter());
    let live = auth::LivePrincipalSource::new(table.clone());
    let app = build_router_with_live_principal_source(schema, Router::new(), table.clone(),
        live.clone(), test_reporter());
    let get = |version: &str, component: &str| {
        let request = Request::builder()
            .uri(format!("/human-files/{version}/components/{component}"))
            .header("authorization", "Bearer test-token-xxxxxxxxxxxxxxxxxxxxx")
            .body(Body::empty())
            .unwrap();
        app.clone().oneshot(request)
    };
    let admissions = || {
        sqlx::query_scalar::<_, i64>(
            "SELECT COUNT(*) FROM public.principal_release_admissions
             WHERE store_id=current_setting('chainworks.store_id') AND run_id=$1 AND principal_id=$2",
        )
        .bind(RUN)
        .bind("test-operator")
        .fetch_one(&pool)
    };

    let before = admissions().await?;
    let response = get(&version, "manifest").await?;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()["content-type"], "application/json");
    assert_eq!(response.headers()["cache-control"], "private, no-store");
    assert_eq!(response.headers()["content-length"], saved.manifest_bytes.len().to_string());
    let released_headers = admissions().await?;
    assert!(released_headers > before, "the headers need their own admission");
    assert_eq!(to_bytes(response.into_body(), 256 * 1024).await?.as_ref(), saved.manifest_bytes);
    assert!(admissions().await? > released_headers, "the bytes need their own admission");

    let expected =
        human::read_component(&pool, RUN.parse()?, &version, &saved.manifest.parts[0].id).await?;
    let response = get(&version, "0").await?;
    assert_eq!(response.headers()["content-type"], saved.manifest.parts[0].mime_type);
    assert_eq!(to_bytes(response.into_body(), 1024 * 1024).await?.as_ref(), expected);

    for component in ["manifest", "0"] {
        let response = get(&version, component).await?;
        assert_eq!(response.status(), StatusCode::OK);
        live.mark_unavailable();
        assert!(
            to_bytes(response.into_body(), 1024 * 1024).await.is_err(),
            "retiring the bearer closes the open {component} stream"
        );
        live.replace(table.clone());
    }

    let manifest = get(&version, "manifest").await?;
    let mut body = get(&version, "0").await?.into_body().into_data_stream();
    let first = body.next().await.unwrap()?;
    assert_eq!(first.as_ref(), &expected[..human::COMPONENT_CHUNK_BYTES]);
    let second = revoke_before_admission(&pool, body.next()).await?;
    assert!(matches!(second, Some(Err(_))), "a denied source stops the next chunk");
    assert!(
        to_bytes(manifest.into_body(), 256 * 1024).await.is_err(),
        "headers sent before the denial release no manifest"
    );
    let unknown = uuid::Uuid::new_v4().to_string();
    for (version, component) in [(&version, "manifest"), (&version, "0"), (&unknown, "manifest")] {
        let response = get(version, component).await?;
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
        assert!(to_bytes(response.into_body(), 1024).await?.is_empty());
    }
    Ok(())
}
