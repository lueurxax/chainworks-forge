use anyhow::{Context, Result};

use sqlx::{Postgres, PgPool, Transaction};

use domain::artifact::{Artifact, ArtifactFormat};
use domain::ids::{ArtifactId, RunId};

pub async fn insert(pool: &PgPool, artifact: &Artifact) -> Result<()> {
    let mut tx = crate::writer::begin_repository_transaction(pool, "artifacts.insert")
        .await
        .context("begin insert artifact")?;
    insert_tx(&mut tx, artifact).await?;
    tx.commit().await.context("commit insert artifact")?;
    Ok(())
}

pub async fn insert_tx(tx: &mut Transaction<'_, Postgres>, artifact: &Artifact) -> Result<()> {
    insert_artifact_query(artifact)
        .execute(&mut **tx)
        .await
        .context("insert artifact")?;
    Ok(())
}

/// Publish the operator entry with a newly imported file. A subsequent
/// stage can wait indefinitely, so it cannot own delivery of this index row.
/// Leave existing invalidations intact for pin changes and older artifacts.
pub async fn insert_declared_tx(
    tx: &mut Transaction<'_, Postgres>,
    artifact: &Artifact,
) -> Result<()> {
    insert_tx(tx, artifact).await?;
    let inserted = sqlx::query(
        "INSERT INTO artifact_index
            (artifact_id, run_id, stage_id, name, format, file_path, is_pinned, report_kind, created_at)
         SELECT id, run_id, stage_id, name, format, file_path, is_pinned, report_kind, created_at
           FROM artifacts WHERE id=$1 AND run_id=$2",
    )
    .bind(artifact.id.to_string())
    .bind(artifact.run_id.to_string())
    .execute(&mut **tx)
    .await
    .context("publish declared artifact index entry")?;
    anyhow::ensure!(
        inserted.rows_affected() == 1,
        "declared artifact index missing"
    );
    Ok(())
}

pub async fn find_by_id(pool: &PgPool, id: ArtifactId) -> Result<Option<Artifact>> {
    let id_str = id.to_string();
    let row = sqlx::query(
        r#"SELECT id, run_id, stage_id, agent_id, name, contract_id, format, file_path,
                  checksum_sha256, size_bytes, provider, model, created_at, is_pinned,
                  report_kind, report_version, agent_execution_id
           FROM artifacts WHERE id = $1"#,
    )
    .bind(id_str)
    .fetch_optional(pool)
    .await
    .context("find artifact by id")?;

    row.map(|r| parse_artifact_row(&r)).transpose()
}

pub async fn list_by_run(pool: &PgPool, run_id: RunId) -> Result<Vec<Artifact>> {
    let run_id_str = run_id.to_string();
    let rows = sqlx::query(
        r#"SELECT id, run_id, stage_id, agent_id, name, contract_id, format, file_path,
                  checksum_sha256, size_bytes, provider, model, created_at, is_pinned,
                  report_kind, report_version, agent_execution_id
           FROM artifacts WHERE run_id = $1 ORDER BY created_at ASC"#,
    )
    .bind(run_id_str)
    .fetch_all(pool)
    .await
    .context("list artifacts by run")?;

    rows.iter().map(parse_artifact_row).collect()
}

pub async fn list_by_stage(
    pool: &PgPool,
    run_id: RunId,
    stage_id: &str,
) -> Result<Vec<Artifact>> {
    let run_id_str = run_id.to_string();
    let rows = sqlx::query(
        r#"SELECT id, run_id, stage_id, agent_id, name, contract_id, format, file_path,
                  checksum_sha256, size_bytes, provider, model, created_at, is_pinned,
                  report_kind, report_version, agent_execution_id
           FROM artifacts WHERE run_id = $1 AND stage_id = $2 ORDER BY created_at ASC"#,
    )
    .bind(run_id_str)
    .bind(stage_id)
    .fetch_all(pool)
    .await
    .context("list artifacts by stage")?;

    rows.iter().map(parse_artifact_row).collect()
}

/// P017 R5 / API-003: list artifacts produced by a specific
/// `AgentExecution` attempt via the direct
/// `artifacts.agent_execution_id` FK. Used by MCP/GraphQL
/// `execution_attempts.artifacts` so retries by the same lead agent
/// don't cross-attach artifacts.
pub async fn list_by_agent_execution(
    pool: &PgPool,
    agent_execution_id: &str,
) -> Result<Vec<Artifact>> {
    let rows = sqlx::query(
        r#"SELECT id, run_id, stage_id, agent_id, name, contract_id, format, file_path,
                  checksum_sha256, size_bytes, provider, model, created_at, is_pinned,
                  report_kind, report_version, agent_execution_id
           FROM artifacts WHERE agent_execution_id = $1 ORDER BY created_at ASC"#,
    )
    .bind(agent_execution_id)
    .fetch_all(pool)
    .await
    .context("list artifacts by agent_execution_id")?;
    rows.iter().map(parse_artifact_row).collect()
}

include!(concat!(env!("OUT_DIR"), "/record-adapters/artifacts.rs"));
