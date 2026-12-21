//! The compact authorization identity and index metadata are installed
//! together. Fail a page if either image is lost, even for an empty list.
use super::{ArtifactIndexRow, ReportIndexRow};
use crate::{
    review_storage::{bounded, REMOTE_DEADLINE},
    session_store::{authority::native, Store},
};
use anyhow::{ensure, Result};
use sqlx::{postgres::PgRow, AssertSqlSafe, FromRow, Row};

const OWNER: &str = "
    FROM public.session_stores s JOIN public.execution_frontiers f USING(store_id)
    CROSS JOIN artifacts_valid v
    LEFT JOIN indexed a ON TRUE
    WHERE s.store_id=$1 AND s.import_sha256=$3 AND f.applied_seq>=$4
      AND current_setting('synchronous_commit')='on' AND v.ok
      AND NOT EXISTS(SELECT 1 FROM public.publication_guards
                     WHERE store_id=$1 AND relation='review_source_quarantine')
    ORDER BY a.meta->>'created_at' COLLATE \"C\",a.id";

async fn rows<T: for<'r> FromRow<'r, PgRow>>(
    store: &Store,
    run: &str,
    select: &'static str,
) -> Result<Vec<T>> {
    let _admission = tokio::time::timeout(REMOTE_DEADLINE, store.publication_read()).await?;
    native::require_confirmed(store)?;
    let sql = format!("{} {select} {OWNER}", include_str!("artifact_check.sql"));
    let records = bounded(
        sqlx::query(AssertSqlSafe(sql))
            .bind(&store.id)
            .bind(run)
            .bind(&store.digest)
            .bind(store.execution_confirmed())
            .fetch_all(&store.pg),
    )
    .await?;
    ensure!(!records.is_empty(), "artifact_index_owner_mismatch");
    let mut result = Vec::with_capacity(records.len());
    for row in records {
        if row.try_get::<Option<String>, _>("id")?.is_some() {
            result.push(T::from_row(&row)?);
        }
    }
    Ok(result)
}

pub(crate) async fn list(store: &Store, run: &str) -> Result<Vec<ArtifactIndexRow>> {
    rows(
        store,
        run,
        r#"
        , indexed AS (
            SELECT r.id,r.meta,g.facts AS origin FROM artifact_rows r
            LEFT JOIN public.publication_guards g ON g.store_id=$1
              AND g.relation='control_artifact_contract_generations'
              AND g.facts->>'artifact_id'=r.id AND g.facts->>'run_id'=$2
        )
        SELECT a.id,a.meta->>'run_id' AS run_id,a.meta->>'stage_id' AS stage_id,
            a.meta->>'agent_id' AS agent_id,a.meta->>'name' AS name,
            a.meta->>'contract_id' AS contract_id,a.meta->>'format' AS format,
            a.meta->>'file_path' AS file_path,a.meta->>'checksum_sha256' AS checksum_sha256,
            (a.meta->>'size_bytes')::bigint AS size_bytes,a.meta->>'provider' AS provider,
            a.meta->>'model' AS model,a.meta->>'created_at' AS created_at,
            a.meta->>'is_pinned'='1' AS is_pinned,a.meta->>'report_kind' AS report_kind,
            (a.meta->>'report_version')::bigint AS report_version,
            a.origin->>'generation_id' AS artifact_generation_id,
            a.origin->>'source_agent_execution_id' AS source_agent_execution_id,
            a.origin->>'source_stage_execution_id' AS source_stage_execution_id,
            a.origin->>'source_session_generation_id' AS source_session_generation_id,
            a.origin->>'source_work_item_id' AS source_work_item_id,
            a.origin->>'supersedes_generation_id' AS supersedes_artifact_generation_id,
            a.origin->>'output_settlement' AS output_settlement,
            a.origin->>'source_generation_verified'='1' AS source_generation_verified
    "#,
    )
    .await
}

pub(crate) async fn reports(store: &Store, run: &str) -> Result<Vec<ReportIndexRow>> {
    rows(store,run,r#"
        , indexed AS (
            SELECT id,meta FROM artifact_rows
            WHERE meta->>'report_kind' IS NOT NULL OR meta->>'format'='report'
        )
        SELECT a.id,a.meta->>'name' AS name,a.meta->>'format' AS format,
            a.meta->>'report_kind' AS report_kind,(a.meta->>'report_version')::bigint AS report_version,
            a.meta->>'file_path' AS file_path,a.meta->>'checksum_sha256' AS checksum_sha256
    "#).await
}
