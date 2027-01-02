//! Accepts one contract version the way the production record path does.
use domain::artifact_contracts::ActiveArtifactGenerationInput;

/// The body is the fixture file when the test wrote one, otherwise an empty object.
pub(crate) async fn import(pool: &sqlx::PgPool, input: ActiveArtifactGenerationInput) -> anyhow::Result<()> {
    let body = std::fs::read(&input.raw_path).unwrap_or_else(|_| b"{}".to_vec());
    import_body(pool, input, &body).await
}

pub(crate) async fn import_body(pool: &sqlx::PgPool, input: ActiveArtifactGenerationInput, body: &[u8]) -> anyhow::Result<()> {
    let run = input.run_id;
    let mut tx = pool.begin().await?;
    db::repos::artifact_contracts::upsert_record_generation_tx(&mut tx, input, body).await?;
    db::repos::artifact_contracts::rebuild_run_state_projection_tx(&mut tx, run).await?;
    tx.commit().await?;
    Ok(())
}
