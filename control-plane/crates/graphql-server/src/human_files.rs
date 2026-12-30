//! Operator-facing publication reads share run scoping and source admission
//! with every native component download.
mod presentation;

use crate::schema::{require_operator_read, AppSchema};
use async_graphql::{Context, Error, Result, SimpleObject, ID};
use axum::{
    body::{Body, Bytes},
    extract::{Extension, Path},
    http::{header, StatusCode},
    response::{IntoResponse, Response},
};
use db::repos::{human_files as files, review_source_access::Recipient};
use domain::ids::RunId;
use futures_util::stream;
use sqlx::PgPool;

#[derive(SimpleObject)]
pub(super) struct HumanFileRow {
    version_id: ID,
    title: String,
    published_at: String,
    approval_id: Option<ID>,
    mime_type: String,
    sha256: String,
    byte_length: i64,
    request_version: Option<i64>,
    bundle_sha256: Option<String>,
}

impl From<files::Metadata> for HumanFileRow {
    fn from(m: files::Metadata) -> Self {
        Self {
            version_id: m.version_id.into(),
            title: m.title,
            published_at: m.published_at,
            approval_id: m.approval_id.map(ID::from),
            mime_type: m.mime_type,
            sha256: m.sha256,
            byte_length: m.byte_length,
            request_version: None,
            bundle_sha256: None,
        }
    }
}

#[derive(SimpleObject)]
pub(super) struct HumanFileComponent {
    component_id: ID,
    part_id: Option<ID>,
    required: Option<bool>,
    title: String,
    mime_type: String,
    sha256: String,
    byte_length: i64,
    stream_url: String,
}

#[derive(SimpleObject)]
pub(super) struct HumanFile {
    #[graphql(flatten)]
    metadata: HumanFileRow,
    content_text: Option<String>,
    manifest_utf8: Option<String>,
    manifest_stream_url: Option<String>,
    components: Vec<HumanFileComponent>,
}

fn recipient(principal: &auth::Principal, run: RunId) -> Result<Recipient> {
    auth::review_context::require_run(principal, run).map_err(Error::new)?;
    if principal.class != auth::PrincipalClass::Operator {
        return Err(Error::new("not_found"));
    }
    Ok(Recipient::Principal {
        run_id: run,
        principal_id: principal.id.clone(),
    })
}

pub(super) async fn list(ctx: &Context<'_>, run_id: ID) -> Result<Vec<HumanFileRow>> {
    require_operator_read(ctx).await?;
    let run = run_id.parse().map_err(|_| Error::new("not_found"))?;
    let reader = recipient(ctx.data::<auth::Principal>()?, run)?;
    let pool = ctx.data::<PgPool>()?;
    let mut presentations = presentation::Presentations::read(pool, run)
        .await
        .map_err(|_| Error::new("material_unavailable"))?;
    Ok(files::list(pool, &reader)
        .await
        .map_err(|_| Error::new("material_unavailable"))?
        .into_iter()
        .map(|row| presentations.describe(row.into()))
        .collect())
}

pub(super) async fn open(ctx: &Context<'_>, version: ID) -> Result<Option<HumanFile>> {
    require_operator_read(ctx).await?;
    let pool = ctx.data::<PgPool>()?;
    let Some(run) = files::owner(pool, &version)
        .await
        .map_err(|_| Error::new("material_unavailable"))?
    else {
        return Ok(None);
    };
    let principal = ctx.data::<auth::Principal>()?;
    let Ok(reader) = recipient(principal, run) else {
        return Ok(None);
    };
    let Some(detail) = files::open(
        pool,
        &reader,
        &version,
        ctx.look_ahead().field("contentText").exists(),
    )
    .await
    .map_err(|_| Error::new("material_unavailable"))?
    else {
        return Ok(None);
    };
    let components = detail
        .components
        .into_iter()
        .map(|p| {
            let component_id = p.ordinal.to_string();
            let stream_url = format!(
                "/human-files/{}/components/{component_id}",
                detail.metadata.version_id
            );
            HumanFileComponent {
                component_id: component_id.into(),
                part_id: None,
                required: None,
                title: p.title,
                mime_type: p.mime_type,
                sha256: p.sha256,
                byte_length: p.byte_length,
                stream_url,
            }
        })
        .collect();
    let file = HumanFile {
        metadata: detail.metadata.into(),
        content_text: detail.content_text,
        manifest_utf8: None,
        manifest_stream_url: None,
        components,
    };
    presentation::describe(pool, run, &principal.id, file)
        .await
        .map_err(|_| Error::new("material_unavailable"))
}

#[derive(SimpleObject)]
pub(super) struct ReportMetadata {
    id: ID,
    name: String,
    format: String,
    report_kind: Option<String>,
    report_version: Option<i64>,
    freshness_state: crate::types::p031::GqlFreshnessState,
    payload_availability_state: crate::types::p031::GqlPayloadAvailabilityState,
    payload_unavailable_reason_code: Option<crate::types::p031::GqlPayloadUnavailableReasonCode>,
    diagnostic_id: Option<String>,
    server_debug_detail: Option<String>,
}

fn report_access<T>(result: anyhow::Result<T>) -> Result<Option<T>> {
    use db::repos::review_source_access::AccessError;
    match result {
        Ok(value) => Ok(Some(value)),
        Err(error) if matches!(error.downcast_ref::<AccessError>(), Some(AccessError::NotFound)) => Ok(None),
        Err(_) => Err(Error::new("material_unavailable")),
    }
}

pub(super) async fn reports(ctx: &Context<'_>, id: ID) -> Result<Vec<ReportMetadata>> {
    require_operator_read(ctx).await?;
    let run: RunId = id.parse().map_err(|_| Error::new("not_found"))?;
    let principal = ctx.data::<auth::Principal>()?;
    recipient(principal, run)?;
    let pool = ctx.data::<PgPool>()?;
    let mut result = Vec::new();
    for row in
        db::repos::projections::list_report_metadata_projection(pool, &run.to_string()).await.map_err(|_| Error::new("material_unavailable"))?
    {
        let Some(access) = report_access(crate::review_context::authorize_artifact(
            pool,
            run,
            &row.id,
            &row.name,
            &row.file_path,
            row.checksum_sha256.as_deref(),
            principal,
        )
        .await)? else {
            continue;
        };
        if report_access(crate::review_context::admit_artifact(pool, &access).await)?.is_none()
        {
            continue;
        }
        result.push(ReportMetadata {
            id: row.id.clone().into(),
            name: row.name,
            format: row.format,
            report_kind: row.report_kind,
            report_version: row.report_version,
            freshness_state: crate::types::p031::GqlFreshnessState::Live,
            payload_availability_state:
                crate::types::p031::GqlPayloadAvailabilityState::MetadataOnly,
            payload_unavailable_reason_code: Some(
                crate::types::p031::GqlPayloadUnavailableReasonCode::PayloadDeferredByP031,
            ),
            diagnostic_id: Some(row.id),
            server_debug_detail: Some(crate::types::artifact::report_metadata_debug_detail()),
        });
    }
    Ok(result)
}

pub(super) async fn download(
    Extension(schema): Extension<AppSchema>,
    Extension(principal): Extension<auth::Principal>,
    Extension(live): Extension<auth::LivePrincipalSource>,
    headers: axum::http::HeaderMap,
    Path((version, component)): Path<(String, String)>,
) -> Response {
    // Use the canonical GraphQL authorization path, including the current
    // deployed boundary policy. The selection never requests an inline body.
    let query = async_graphql::Request::new(
        "query HumanFileAccess($version:ID!){humanFile(versionId:$version){versionId}}",
    )
    .variables(async_graphql::Variables::from_json(
        serde_json::json!({"version":version}),
    ))
    .data(principal.clone());
    let access = schema.execute(query).await;
    if !access.errors.is_empty()
        || access
            .data
            .into_json()
            .ok()
            .and_then(|v| v["humanFile"]["versionId"].as_str().map(str::to_owned))
            .as_deref()
            != Some(&version)
    {
        return StatusCode::NOT_FOUND.into_response();
    }
    let Some(pool) = schema.data::<PgPool>() else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    let Ok(Some(run)) = files::owner(pool, &version).await else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let Ok(reader) = recipient(&principal, run) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let part = match presentation::Material::open(pool, &reader, &principal.id, &version, &component)
        .await
    {
        Ok(Some(p)) => p,
        Ok(None) => return StatusCode::NOT_FOUND.into_response(),
        Err(_) => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    };
    #[cfg(test)]
    header_release_test_hook::pause().await;
    let mime = part.mime_type();
    let length = part.length();
    let Some(fingerprint) = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| auth::extract_bearer_token(v).ok())
        .map(auth::token_fingerprint)
    else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    if live.resolve_principal_by_id_and_token_fingerprint(&principal.id, &fingerprint)
        .ok().as_ref() != Some(&principal)
    {
        return StatusCode::NOT_FOUND.into_response();
    }
    // Dropping or re-scoping the bearer also interrupts in-flight media. Keep
    // only its fingerprint, and recheck after chunk I/O before yielding bytes.
    let body = stream::try_unfold(
        (part, live, principal, fingerprint),
        |(mut reader, live, principal, fingerprint)| async move {
            let chunk = reader.next_chunk().await.map_err(std::io::Error::other)?;
            let current =
                live.resolve_principal_by_id_and_token_fingerprint(&principal.id, &fingerprint);
            if current.ok().as_ref() != Some(&principal) {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "material unavailable",
                ));
            }
            Ok(chunk.map(|bytes| (Bytes::from(bytes), (reader, live, principal, fingerprint))))
        },
    );
    Response::builder()
        .header(header::CONTENT_TYPE, mime)
        .header(header::CONTENT_LENGTH, length)
        .header(header::CACHE_CONTROL, "private, no-store")
        .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff")
        .header(header::CONTENT_DISPOSITION, "attachment")
        .body(Body::from_stream(body))
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

#[cfg(test)]
pub(crate) mod header_release_test_hook {
    use std::{future::Future, sync::Arc};
    use tokio::sync::Notify;

    #[derive(Default)]
    pub(crate) struct Pause {
        pub(crate) reached: Notify,
        pub(crate) proceed: Notify,
    }

    tokio::task_local! {
        static PAUSE: Arc<Pause>;
    }

    pub(crate) async fn scope<T>(pause: Arc<Pause>, future: impl Future<Output = T>) -> T {
        PAUSE.scope(pause, future).await
    }

    pub(super) async fn pause() {
        if let Ok(pause) = PAUSE.try_with(Arc::clone) {
            pause.reached.notify_one();
            pause.proceed.notified().await;
        }
    }
}
