use super::*;
use crate::repos::review_source_access::{self, Recipient};
use domain::review_context::SourceReference;

/// Resolve a staged command, never the latest generation of the run. A
/// recovered execution must have the durable reclaim association as well as
/// the matching work item and byte-for-byte identical output set.
pub async fn accepted_submission_generation(
    pool: &PgPool,
    req: &CommitOutputs<'_>,
    principal_id: &str,
) -> Result<Option<i64>> {
    let objects = objects::Objects::new(None, req.outputs)?;
    let digest = fingerprint(req, &BTreeSet::new(), &objects)?;
    // Standalone test databases have their own schema. On a managed store the
    // submission, recovery link and accepted generation must all belong to
    // the same authoritative PostgreSQL store and publication frontier.
    const LOOKUP: &str = include_str!("receipt.sql");
    let store = crate::session_store::get(pool);
    let mut guard = None;
    let (target, query) = if let Some(owner) = store.as_ref() {
        guard = Some(super::super::native_read::admit(pool, owner).await?);
        const SCOPED: &str = concat!("WITH
            workflow_output_submissions AS (SELECT * FROM public.workflow_output_submissions WHERE store_id=$8),
            workflow_output_generations AS (SELECT * FROM public.workflow_output_generations WHERE store_id=$8),
            workflow_output_versions AS (SELECT * FROM public.workflow_output_versions WHERE store_id=$8),
            workflow_output_submission_origins AS (SELECT * FROM public.workflow_output_submission_origins WHERE store_id=$8),
            workflow_output_recovery_sources AS (SELECT * FROM public.workflow_output_recovery_sources WHERE store_id=$8)
            ", include_str!("receipt.sql"));
        (&owner.pg, SCOPED)
    } else {
        authority::visible(pool).await?;
        (pool, LOOKUP)
    };
    let query = sqlx::query(query)
        .bind(req.run_id.to_string())
        .bind(req.stage_execution_id)
        .bind(req.agent_execution_id.ok_or(OutputError::Scope)?)
        .bind(req.expected_generation)
        .bind(req.idempotency_key)
        .bind(digest)
        .bind(i64::try_from(objects.hashes.len())? + 1);
    let rows = if let Some(owner) = store.as_ref() {
        crate::review_storage::bounded(query.bind(&owner.id).fetch_all(target)).await?
    } else {
        query.fetch_all(target).await?
    };
    drop(guard);
    let Some(first) = rows.first() else {
        return Ok(None);
    };
    let generation: i64 = first.try_get("generation")?;
    anyhow::ensure!(
        generation > req.expected_generation && rows.len() == objects.hashes.len(),
        OutputError::Corrupt
    );
    let mut sources = Vec::with_capacity(rows.len());
    for row in rows {
        let name: String = row.try_get("name").map_err(|_| OutputError::Corrupt)?;
        let hash: String = row.try_get("sha256").map_err(|_| OutputError::Corrupt)?;
        anyhow::ensure!(
            row.try_get::<i64, _>("generation")? == generation
                && objects.hashes.get(name.as_str()) == Some(&hash),
            OutputError::Corrupt
        );
        sources.push(SourceReference {
            run_id: req.run_id,
            name,
            producing_generation: generation,
            source_sha256: hash,
        });
    }
    let recipient = Recipient::Principal {
        run_id: req.run_id,
        principal_id: principal_id.to_owned(),
    };
    let receipt = review_source_access::authorize(pool, &recipient, &sources)
        .await
        .map_err(|_| OutputError::NotFound)?;
    review_source_access::admit_release(pool, &recipient, &sources, Some(&receipt))
        .await
        .map_err(|_| OutputError::NotFound)?;
    Ok(Some(generation))
}
