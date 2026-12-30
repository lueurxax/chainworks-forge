//! What a saved approval presentation adds to its ordinary publication: the
//! request revision, the bundle digest and the exact bytes behind that digest.
use super::{HumanFile, HumanFileRow};
use anyhow::Result;
use db::repos::{
    human_files::{self as files, PartStream},
    human_presentations::{
        self as human,
        approvals::{authorize, PresentationRelease},
    },
    review_source_access::Recipient,
};
use domain::{human_presentations::PresentationError, ids::RunId};
use sqlx::PgPool;
use std::collections::HashMap;

/// The manifest is not one of its own parts, so it has a name and no ordinal.
const MANIFEST: &str = "manifest";

/// Read before the rows it describes: the list admits its sources last, and a
/// saved presentation never changes.
pub(super) struct Presentations(HashMap<String, human::HumanFileSummary>);

impl Presentations {
    pub(super) async fn read(pool: &PgPool, run: RunId) -> Result<Self> {
        let saved = human::list_human_files(pool, run).await?;
        Ok(Self(saved.into_iter().map(|s| (s.version_id.clone(), s)).collect()))
    }

    pub(super) fn describe(&mut self, mut row: HumanFileRow) -> HumanFileRow {
        if let Some(saved) = self.0.remove(row.version_id.as_str()) {
            row.request_version = saved.request_version;
            row.bundle_sha256 = Some(saved.bundle_sha256);
        }
        row
    }
}

/// `None` when the reader may no longer see the version.
pub(super) async fn describe(
    pool: &PgPool,
    run: RunId,
    principal: &str,
    mut file: HumanFile,
) -> Result<Option<HumanFile>> {
    let version = file.metadata.version_id.to_string();
    if !human::exists(pool, &version).await? {
        return Ok(Some(file));
    }
    visible(async {
        let saved = human::read_manifest(pool, run, &version).await?;
        // The manifest was checked against these components in this order.
        for (component, part) in file.components.iter_mut().zip(&saved.manifest.parts) {
            component.part_id = Some(part.id.clone().into());
            component.required = Some(part.required);
        }
        let release = PresentationRelease::from_manifest(run, principal, &saved.manifest);
        file.metadata.request_version = saved.summary.request_version;
        file.metadata.bundle_sha256 = Some(saved.summary.bundle_sha256);
        file.manifest_utf8 = Some(String::from_utf8(saved.manifest_bytes)?);
        file.manifest_stream_url = Some(format!("/human-files/{version}/components/{MANIFEST}"));
        release.admit(pool).await?;
        Ok(file)
    }
    .await)
}

fn visible<T>(result: Result<T>) -> Result<Option<T>> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(e) if e.downcast_ref() == Some(&PresentationError::NotFound) => Ok(None),
        Err(error) => Err(error),
    }
}

/// One downloadable body of a publication.
pub(super) enum Material {
    Part(PartStream),
    Manifest { pool: PgPool, release: PresentationRelease, length: i64, bytes: Option<Vec<u8>> },
}

impl Material {
    pub(super) async fn open(
        pool: &PgPool,
        reader: &Recipient,
        principal: &str,
        version: &str,
        component: &str,
    ) -> Result<Option<Self>> {
        if component != MANIFEST {
            return Ok(files::stream(pool, reader, version, component).await?.map(Self::Part));
        }
        let run = reader.run_id();
        visible(async {
            authorize(pool, run, version, principal).await?;
            let saved = human::read_manifest(pool, run, version).await?;
            let release = PresentationRelease::from_manifest(run, principal, &saved.manifest);
            release.admit(pool).await?;
            Ok(Self::Manifest {
                pool: pool.clone(),
                release,
                length: saved.summary.manifest_size,
                bytes: Some(saved.manifest_bytes),
            })
        }
        .await)
    }

    pub(super) fn mime_type(&self) -> String {
        match self {
            Self::Part(part) => part.metadata.mime_type.clone(),
            Self::Manifest { .. } => "application/json".into(),
        }
    }

    pub(super) fn length(&self) -> i64 {
        match self {
            Self::Part(part) => part.metadata.byte_length,
            Self::Manifest { length, .. } => *length,
        }
    }

    /// Both kinds admit their sources again just before the bytes leave.
    pub(super) async fn next_chunk(&mut self) -> Result<Option<Vec<u8>>> {
        match self {
            Self::Part(part) => part.next_chunk().await,
            Self::Manifest { pool, release, bytes, .. } => {
                let Some(bytes) = bytes.take() else { return Ok(None) };
                release.admit(pool).await?;
                Ok(Some(bytes))
            }
        }
    }
}
