//! Operator reads of saved approval material beneath the run resource. The
//! manifest leaves exactly as it was saved, and bodies are paged.
use anyhow::{ensure, Result};
use base64::{engine::general_purpose::STANDARD, Engine};
use db::repos::human_presentations::{
    self as human,
    approvals::{admit_metadata_release, authorize, PresentationRelease},
    COMPONENT_CHUNK_BYTES,
};
use domain::{
    human_presentations::{sha256, HumanPart, PresentationError as Error},
    ids::RunId,
};
use serde_json::{json, Value};
use sqlx::PgPool;

/// `path` follows `run://{run}/human-files/`. A denied version and a missing
/// one give the same answer.
pub async fn read(pool: &PgPool, run: &str, path: &str, principal: &auth::Principal) -> Result<Value> {
    let run: RunId = run.parse().map_err(|_| Error::NotFound)?;
    ensure!(
        principal.class == auth::PrincipalClass::Operator
            && auth::review_context::require_run(principal, run).is_ok(),
        Error::NotFound
    );
    if path.is_empty() {
        return list(pool, run, &principal.id).await;
    }
    let (version, tail) = path.split_once('/').ok_or(Error::NotFound)?;
    authorize(pool, run, version, &principal.id).await?;
    let saved = human::read_manifest(pool, run, version).await?;
    let release = PresentationRelease::from_manifest(run, &principal.id, &saved.manifest);
    let base = format!("run://{run}/human-files/{version}");
    let response = match tail.split('/').collect::<Vec<_>>()[..] {
        ["manifest"] => {
            let components = saved.manifest.parts.iter().enumerate().map(|(index, part)| {
                json!({
                    "part_id": part.id,
                    "mime_type": part.mime_type,
                    "byte_length": part.length,
                    "sha256": part.sha256,
                    "required": part.required,
                    "resource": format!("{base}/components/{index}/chunks/{{chunk}}"),
                })
            });
            json!({
                "schema_version": "human_file_read.v1",
                "version_id": version,
                "bundle_sha256": saved.summary.bundle_sha256,
                "components": components.collect::<Vec<_>>(),
                "manifest_utf8": String::from_utf8(saved.manifest_bytes)?,
            })
        }
        ["components", index, "chunks", chunk] => {
            let part = saved.manifest.parts.get(position(index)?).ok_or(Error::NotFound)?;
            component(pool, version, part, position(chunk)?).await?
        }
        _ => return Err(Error::NotFound.into()),
    };
    // The sources are admitted after the last read, just before the bytes leave.
    release.admit(pool).await?;
    Ok(response)
}

async fn list(pool: &PgPool, run: RunId, principal: &str) -> Result<Value> {
    let mut rows = Vec::new();
    for saved in human::list_human_files(pool, run).await? {
        match admit_metadata_release(pool, run, &saved.version_id, principal).await {
            Ok(()) => {}
            Err(error) if error.is::<Error>() => continue,
            Err(error) => return Err(error),
        }
        rows.push(json!({
            "manifest_resource": format!("run://{run}/human-files/{}/manifest", saved.version_id),
            "version_id": saved.version_id,
            "title": saved.title,
            "published_at": saved.published_at,
            "approval_id": saved.approval_id,
            "request_version": saved.request_version,
            "bundle_sha256": saved.bundle_sha256,
        }));
    }
    Ok(Value::Array(rows))
}

/// One resource has one spelling, so `01` and `+1` name nothing.
fn position(text: &str) -> Result<usize> {
    let value: usize = text.parse().map_err(|_| Error::NotFound)?;
    ensure!(value.to_string() == text, Error::NotFound);
    Ok(value)
}

/// Reads one stored chunk and no sibling. The client checks the joined chunks
/// against the component digest in the manifest.
async fn component(pool: &PgPool, version: &str, part: &HumanPart, chunk: usize) -> Result<Value> {
    let offset = chunk.checked_mul(COMPONENT_CHUNK_BYTES).ok_or(Error::NotFound)? as u64;
    ensure!(offset < part.length || part.length == 0 && chunk == 0, Error::NotFound);
    let size = (part.length - offset).min(COMPONENT_CHUNK_BYTES as u64);
    let bytes = if size == 0 {
        Vec::new()
    } else {
        let (digest, body): (String, Vec<u8>) = sqlx::query_as(
            "SELECT chunk_sha256,body FROM human_file_chunks WHERE object_sha256=$1 AND ordinal=$2",
        )
        .bind(&part.sha256)
        .bind(i64::try_from(chunk)?)
        .fetch_optional(pool)
        .await?
        .ok_or(Error::Unavailable)?;
        ensure!(body.len() as u64 == size && sha256(&body) == digest, Error::Unavailable);
        body
    };
    Ok(json!({
        "version_id": version,
        "part_id": part.id,
        "offset": offset,
        "total_byte_length": part.length,
        "sha256": part.sha256,
        "bytes_base64": STANDARD.encode(&bytes),
        "eof": offset + size == part.length,
    }))
}
