use super::*;
use domain::artifact::Artifact;
use domain::ids::ArtifactId;

/// Rejected outputs and diagnostic packets have no authority over transitions.
/// Store them under the same object durability policy, in a different namespace.
pub async fn store_diagnostic(
    pool: &PgPool,
    artifact: &mut Artifact,
    body: String,
) -> Result<()> {
    let size = body.len();
    let digest = sha256_hex(body.as_bytes());
    let values = BTreeMap::from([("diagnostic".to_owned(), body)]);
    let root = {
        let mut conn = pool.acquire().await?;
        crate::repos::review_source_access::require_source_production(&mut conn).await?;
        object_root(&mut conn).await?
    };
    let objects = Objects::new(root, &values)?;
    objects.make_durable().await?;
    let id = artifact.id.to_string();
    artifact.file_path = format!("chainworks://runs/{}/diagnostics/{id}", artifact.run_id);
    artifact.size_bytes = Some(size as i64);
    artifact.checksum_sha256 = Some(digest.clone());
    let mut tx =
        crate::writer::begin_repository_transaction(pool, "workflow_outputs.diagnostic").await?;
    objects.register(&mut tx).await?;
    crate::repos::artifacts::insert_tx(&mut tx, artifact).await?;
    sqlx::query("INSERT INTO workflow_diagnostics(artifact_id,sha256) VALUES ($1,$2)")
        .bind(id)
        .bind(digest)
        .execute(&mut **tx)
        .await?;
    tx.commit().await?;
    Ok(())
}

pub async fn read_diagnostic(pool: &PgPool, run: RunId, id: ArtifactId) -> Result<String> {
    let mut conn = pool.acquire().await?;
    let digest: String = sqlx::query_scalar(
        "SELECT d.sha256 FROM workflow_diagnostics d JOIN artifacts a ON a.id=d.artifact_id
         WHERE d.artifact_id=$1 AND a.run_id=$2",
    )
    .bind(id.to_string())
    .bind(run.to_string())
    .fetch_one(&mut *conn)
    .await?;
    let read = objects::prepare_read(&mut conn, &digest).await?;
    drop(conn);
    publication::diagnostic(pool, run, &id.to_string(), &digest).await?;
    read.read_detached().await
}
