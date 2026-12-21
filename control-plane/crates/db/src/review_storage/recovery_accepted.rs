//! Reconcile accepted records inside the applicable restore barrier. A
//! placement transfer does not create another acceptance event.
use super::super::{candidates, decisions, is_review_output};
use super::*;

#[derive(sqlx::FromRow, PartialEq, Eq)]
pub(super) struct Acceptance {
    pub(super) event_id: i64,
    pub run_id: String,
    pub generation: i64,
    pub candidate_id: String,
    pub(super) request_hash: String,
    pub(super) manifest_hash: String,
}

pub(super) async fn basis(conn: &mut sqlx::PgConnection) -> Result<Vec<Acceptance>> {
    Ok(sqlx::query_as(
        "SELECT a.event_id,a.run_id,a.generation,a.candidate_id,a.request_hash,a.manifest_hash
           FROM forge.review_storage_routes r JOIN forge.review_storage_acceptances a ON a.run_id=r.run_id
          WHERE r.backend='postgresql_v1' AND r.state='held' ORDER BY a.event_id",
    ).fetch_all(conn).await?)
}

impl Acceptance {
    pub(super) async fn manifest(&self, pool: &PgPool) -> Result<Manifest> {
        let json: String = sqlx::query_scalar(
            "SELECT manifest_json FROM review_storage_candidates WHERE candidate_id=$1 AND run_id=$2
             AND request_hash=$3 AND manifest_hash=$4 AND state='accepted'",
        )
        .bind(&self.candidate_id)
        .bind(&self.run_id)
        .bind(&self.request_hash)
        .bind(&self.manifest_hash)
        .fetch_one(pool)
        .await?;
        ensure!(
            sha256_hex(json.as_bytes()) == self.manifest_hash,
            StorageError::Integrity
        );
        let manifest: Manifest = serde_json::from_str(&json)?;
        ensure!(manifest.run_id == self.run_id, StorageError::Integrity);
        let mut conn = pool.acquire().await?;
        let run = self.run_id.parse()?;
        for (name, body) in &manifest.outputs {
            if is_review_output(name) {
                let location = candidates::location_tx(&mut conn, run, name, self.generation)
                    .await?
                    .ok_or(StorageError::Missing)?;
                ensure!(
                    location.candidate_id == self.candidate_id
                        && location.manifest_hash == self.manifest_hash
                        && location.reference == *body,
                    StorageError::Integrity
                );
            }
        }
        for (id, d) in &manifest.decisions {
            let committed: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM review_storage_decisions
                 WHERE run_id=$1 AND name=$2 AND generation=$3 AND decision_id=$4 AND candidate_id=$5
                   AND fragment_id=$6 AND selector=$7 AND source_sha256=$8 AND access_scope_id=$9
                   AND sha256=$10 AND size_bytes=$11 AND mime_type=$12)",
            )
            .bind(&self.run_id)
            .bind(&d.output_name)
            .bind(self.generation)
            .bind(&d.decision_id)
            .bind(&self.candidate_id)
            .bind(id)
            .bind(&d.selector)
            .bind(&d.source_sha256)
            .bind(&d.body.access_scope_id)
            .bind(&d.body.sha256)
            .bind(d.body.size_bytes)
            .bind(&d.body.mime_type)
            .fetch_one(&mut *conn)
            .await?;
            ensure!(committed, StorageError::Missing);
        }
        Ok(manifest)
    }

    pub(super) fn check(&self, c: &CapturedCandidate) -> Result<()> {
        ensure!(
            c.candidate_id == self.candidate_id
                && c.run_id == self.run_id
                && c.request_hash == self.request_hash
                && c.manifest_hash == self.manifest_hash,
            StorageError::Integrity
        );
        validate_candidate(c)
    }

    pub(super) async fn source(
        &self,
        pool: &PgPool,
    ) -> Result<CapturedCandidate> {
        let archive = archive::restore_pointer(pool, self).await?;
        if let Some((path, hash)) = archive {
            let from_archive = async {
                ensure!(
                    Path::new(&path).file_name().and_then(OsStr::to_str)
                        == Some(format!("accepted-{}-{hash}.json", self.event_id).as_str()),
                    StorageError::Integrity
                );
                let bytes = tokio::fs::read(&path).await?;
                ensure!(sha256_hex(&bytes) == hash, StorageError::Integrity);
                let candidate: CapturedCandidate = serde_json::from_slice(&bytes)?;
                self.check(&candidate)?;
                proof_files::restore_archive(pool, Path::new(&path), self.generation, &candidate)
                    .await?;
                Ok::<_, anyhow::Error>(candidate)
            }
            .await;
            if let Ok(candidate) = from_archive {
                return Ok(candidate);
            }
        }
        anyhow::bail!(StorageError::Missing)
    }
}
