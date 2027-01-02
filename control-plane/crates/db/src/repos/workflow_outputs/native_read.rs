//! Verify the exact PostgreSQL receipt and its body at one generation.
//! A control publication has no provider terminal. An agent publication
//! must still be corroborated by the independent terminal record.
use super::{
    candidates, objects, review_storage, sha256_hex, OutputError, OutputVersion, StorageError,
};
use crate::session_store::{self, authority, Store};
use anyhow::{ensure, Result};
use domain::ids::RunId;
use sqlx::{postgres::PgRow, Row, PgPool};
use tokio::sync::OwnedRwLockReadGuard;

pub(super) enum Read {
    Settled(Option<OutputVersion>),
    Coupled,
}

pub(super) async fn admit(pool: &PgPool, owner: &Store) -> Result<OwnedRwLockReadGuard<()>> {
    let guard = session_store::publication_read(pool)
        .await
        .ok_or(StorageError::Unavailable)?;
    authority::native::require_known(owner).map_err(|_| StorageError::Unavailable)?;
    authority::confirm(pool)
        .await
        .map_err(|_| StorageError::Unavailable)?;
    Ok(guard)
}

pub(super) async fn head(pool: &PgPool, run: RunId) -> Result<Option<i64>> {
    let Some(owner) = session_store::get(pool) else {
        return Ok(None);
    };
    let _admission = admit(pool, &owner).await?;
    let (exists, current, settled): (bool, i64, i64) = review_storage::bounded(
        sqlx::query_as(
            "SELECT EXISTS(SELECT 1 FROM public.publication_guards r
                     WHERE r.store_id=s.store_id AND r.relation='runs' AND r.identity=$3),
                    COALESCE((SELECT MAX(generation) FROM public.workflow_output_generations
                     WHERE store_id=s.store_id AND run_id=$3),0),
                    COALESCE((SELECT MAX(generation) FROM public.publication_settlements
                     WHERE store_id=s.store_id AND run_id=$3),0)
             FROM public.session_stores s JOIN public.execution_frontiers f USING(store_id)
             WHERE s.store_id=$1 AND s.import_sha256=$2 AND f.applied_seq>=$4",
        )
        .bind(&owner.id)
        .bind(&owner.digest)
        .bind(run.to_string())
        .bind(owner.execution_confirmed())
        .fetch_one(&owner.pg),
    )
    .await?;
    ensure!(exists, OutputError::NotFound);
    ensure!(current >= settled, StorageError::Integrity);
    Ok((current == settled).then_some(current))
}

// Resolve the version, explicit absence and independent terminal record at the
// same snapshot. A missing newer version must never expose an older result.
const RESOLVE: &str = r#"
WITH bounds AS (
    SELECT r.identity AS run_id, route.facts->>'backend' AS backend,
      ($4::bigint=0 OR EXISTS(SELECT 1 FROM public.workflow_output_generations
        WHERE store_id=$1 AND run_id=$3 AND generation=$4)) AS valid_frontier,
      COALESCE((SELECT MAX(generation) FROM public.workflow_output_versions
        WHERE store_id=$1 AND run_id=$3 AND generation<=$4 AND name=$5),0) AS version,
      COALESCE((SELECT MAX(generation) FROM public.workflow_output_absences
        WHERE store_id=$1 AND run_id=$3 AND generation<=$4 AND name=$5),0) AS absence,
      COALESCE((SELECT MAX(generation) FROM public.publication_settlements
        WHERE store_id=$1 AND run_id=$3 AND generation<=$4 AND
          (terminal->'publication'->'published_names' ? $5 OR
           terminal->'publication'->'absences' ? $5)),0) AS announced
    FROM public.session_stores s JOIN public.execution_frontiers f USING(store_id)
    LEFT JOIN public.publication_guards r ON r.store_id=s.store_id
        AND r.relation='runs' AND r.identity=$3
    LEFT JOIN public.publication_guards route ON route.store_id=s.store_id
        AND route.relation='review_storage_routes' AND route.identity=$3
    WHERE s.store_id=$1 AND s.import_sha256=$2 AND f.applied_seq>=$6
), point AS (
    SELECT run_id,backend,valid_frontier,version,absence,announced,GREATEST(version,absence) AS gen
    FROM bounds
)
SELECT p.run_id,p.backend,p.valid_frontier,p.version,p.absence,p.announced,p.gen,
       z.generation AS settled,
       (z.generation IS NULL AND g.agent_execution_id IS NULL
        AND stage.facts->>'run_id'=$3 AND a.request_hash=g.request_hash
        AND a.manifest_hash=c.manifest_hash AND c.request_hash=g.request_hash
        AND c.idempotency_key=g.idempotency_key AND c.expected_generation=g.base_generation
        AND c.route_epoch=a.route_epoch AND c.state='accepted'
        AND a.receipt_json::jsonb=JSONB_BUILD_OBJECT('schema_version',1,'run_id',g.run_id,
            'generation',g.generation,'candidate_id',c.candidate_id,'manifest_hash',c.manifest_hash,
            'accepted_at_ms',a.accepted_at_ms)
        AND v.generation=g.generation AND o.sha256=v.sha256
        AND (o.inline_body IS NULL OR ENCODE(SHA256(DECODE(o.inline_body,'hex')),'hex')=v.sha256)
       ) IS TRUE AS control_version,
       CASE WHEN p.gen=0 THEN EXISTS(
           SELECT 1 FROM public.workflow_output_generations prev
            WHERE prev.store_id=$1 AND prev.run_id=$3 AND prev.generation<=$4
              AND NOT EXISTS(SELECT 1 FROM public.publication_settlements t
                 WHERE t.store_id=$1 AND t.run_id=$3 AND t.generation=prev.generation))
       ELSE FALSE END AS coupled_history,
       g.base_generation,g.stage_execution_id,g.agent_execution_id,g.inputs_json,
       stage.facts->>'stage_id' AS stage_id,(stage.facts->>'iteration')::bigint AS iteration,
       (stage.facts->>'attempt_number')::bigint AS attempt_number,
       v.sha256,o.size_bytes,
       CASE WHEN $7 AND NOT ($8 AND p.backend='postgresql_v1') THEN o.inline_body END AS body,
       c.candidate_id,c.manifest_json,c.manifest_hash,
       l.candidate_id AS location_id,l.access_scope_id,l.sha256 AS location_hash,
       l.size_bytes AS location_size,l.mime_type,
       (g.agent_execution_id=z.agent_execution_id AND stage.facts->>'run_id'=$3
        AND z.terminal->'claim'->>'run_id'=g.run_id
        AND z.terminal->'claim'->>'stage_execution_id'=g.stage_execution_id
        AND z.terminal->'claim'->>'agent_execution_id'=g.agent_execution_id
        AND a.request_hash=g.request_hash AND a.manifest_hash=c.manifest_hash
        AND c.request_hash=g.request_hash AND c.idempotency_key=g.idempotency_key
        AND c.expected_generation=g.base_generation AND c.route_epoch=a.route_epoch
        AND c.state='accepted' AND c.candidate_id=z.terminal->'publication'->>'candidate_id'
        AND c.manifest_hash=z.terminal->'publication'->>'manifest_hash'
        AND c.request_hash=z.terminal->'publication'->>'request_hash'
        AND a.receipt_json::jsonb=JSONB_BUILD_OBJECT('schema_version',1,'run_id',g.run_id,
            'generation',g.generation,'candidate_id',c.candidate_id,'manifest_hash',c.manifest_hash,
            'accepted_at_ms',a.accepted_at_ms)
        AND COALESCE((SELECT JSONB_AGG(TO_JSONB(i)-'store_id'-'run_id'-'generation'
              ORDER BY i.name COLLATE "C") FROM public.workflow_output_input_provenance i
             WHERE i.store_id=$1 AND i.run_id=$3 AND i.generation=p.gen),'[]'::jsonb)
            =z.terminal->'publication'->'provenance') IS TRUE AS accepted,
       (EXISTS(SELECT 1 FROM JSONB_ARRAY_ELEMENTS(z.terminal->'publication'->'versions') AS items(x)
              WHERE x->>'name'=$5 AND x->>'sha256'=v.sha256
                AND (x->>'size_bytes')::bigint=o.size_bytes
                AND x->>'next_stage_hint' IS NOT DISTINCT FROM v.next_stage_hint
                AND x->>'next_action_hint' IS NOT DISTINCT FROM v.next_action_hint)
        AND (o.inline_body IS NULL OR ENCODE(SHA256(DECODE(o.inline_body,'hex')),'hex')=v.sha256))
        IS TRUE AS body_valid
  FROM point p
  LEFT JOIN public.publication_settlements z ON z.store_id=$1 AND z.run_id=$3 AND z.generation=p.gen
  LEFT JOIN public.workflow_output_generations g ON g.store_id=$1 AND g.run_id=$3 AND g.generation=p.gen
  LEFT JOIN public.publication_guards stage ON stage.store_id=$1 AND stage.relation='stage_executions'
       AND stage.identity=g.stage_execution_id
  LEFT JOIN public.workflow_output_versions v ON v.store_id=$1 AND v.run_id=$3 AND v.generation=p.gen AND v.name=$5
  LEFT JOIN public.workflow_output_objects o ON o.store_id=$1 AND o.sha256=v.sha256
  LEFT JOIN public.publication_acceptances a ON a.store_id=$1 AND a.run_id=$3 AND a.generation=p.gen
  LEFT JOIN public.publication_candidates c ON c.store_id=$1 AND c.run_id=$3 AND c.candidate_id=a.candidate_id
  LEFT JOIN public.publication_locations l ON l.store_id=$1 AND l.run_id=$3 AND l.generation=p.gen AND l.name=$5
"#;

pub(super) async fn version(
    pool: &PgPool,
    run: RunId,
    name: &str,
    at: i64,
    content: bool,
) -> Result<Read> {
    let Some(owner) = session_store::get(pool) else {
        return Ok(Read::Coupled);
    };
    let admission = admit(pool, &owner).await?;
    resolve(&owner, admission, run, name, at, content, false).await
}

pub(crate) async fn exact(
    owner: &Store,
    source: &domain::review_context::SourceReference,
    content: bool,
) -> Result<OutputVersion> {
    source.validate()?;
    let admission = owner.publication_read().await;
    authority::native::require_confirmed(owner)?;
    let result = resolve(
        owner, admission, source.run_id, &source.name, source.producing_generation, content, true,
    ).await?;
    let Read::Settled(Some(record)) = result else {
        return Err(OutputError::NotFound.into());
    };
    ensure!(
        record.generation == source.producing_generation
            && record.sha256 == source.source_sha256
            && (!content || sha256_hex(record.content.as_bytes()) == source.source_sha256),
        OutputError::Corrupt
    );
    Ok(record)
}

async fn resolve(
    owner: &Store,
    admission: OwnedRwLockReadGuard<()>,
    run: RunId,
    name: &str,
    at: i64,
    content: bool,
    exact_source: bool,
) -> Result<Read> {
    ensure!(at >= 0, OutputError::GenerationConflict);
    let review = review_storage::is_review_output(name);
    let row = review_storage::bounded(
        sqlx::query(RESOLVE)
            .bind(&owner.id)
            .bind(&owner.digest)
            .bind(run.to_string())
            .bind(at)
            .bind(name)
            .bind(owner.execution_confirmed())
            .bind(content)
            .bind(review)
            .fetch_one(&owner.pg),
    )
    .await?;
    drop(admission);
    ensure!(
        row.try_get::<Option<&str>, _>("run_id")?.is_some(),
        OutputError::NotFound
    );
    ensure!(
        row.try_get::<bool, _>("valid_frontier")?,
        OutputError::GenerationConflict
    );
    let generation: i64 = row.try_get("gen")?;
    let announced: i64 = row.try_get("announced")?;
    ensure!(announced <= generation, StorageError::Integrity);
    if generation == 0 && !row.try_get::<bool, _>("coupled_history")? {
        return Ok(Read::Settled(None));
    }
    let control = row.try_get::<Option<i64>, _>("settled")?.is_none();
    if control {
        if !exact_source {
            return Ok(Read::Coupled);
        }
        ensure!(
            generation == at && generation > announced && row.try_get::<bool, _>("control_version")?,
            StorageError::Integrity
        );
    } else {
        ensure!(
            generation == announced && row.try_get::<bool, _>("accepted")?,
            StorageError::Integrity
        );
    }
    let raw: &str = row.try_get("manifest_json")?;
    ensure!(
        sha256_hex(raw.as_bytes()) == row.try_get::<&str, _>("manifest_hash")?,
        StorageError::Integrity
    );
    let manifest: candidates::Manifest =
        serde_json::from_str(raw).map_err(|_| StorageError::Integrity)?;
    let inputs: Vec<String> = serde_json::from_str(row.try_get("inputs_json")?)?;
    let base_generation = row.try_get("base_generation")?;
    ensure!(
        manifest.schema_version == 1
            && manifest.run_id == run.to_string()
            && manifest.expected_generation == base_generation
            && manifest.inputs == inputs,
        StorageError::Integrity
    );
    if row.try_get::<i64, _>("absence")? == generation {
        ensure!(
            manifest.absences.iter().any(|n| n == name)
                && !manifest.outputs.contains_key(name)
                && row.try_get::<i64, _>("version")? < generation,
            StorageError::Integrity
        );
        return Ok(Read::Settled(None));
    }
    let body = manifest.outputs.get(name).ok_or(StorageError::Integrity)?;
    ensure!(
        (if control {
            manifest.remote_outputs.contains(name) == review
        } else {
            row.try_get::<bool, _>("body_valid")?
        }) && row.try_get::<&str, _>("sha256")? == body.sha256
            && row.try_get::<i64, _>("size_bytes")? == body.size_bytes
            && body.access_scope_id == format!("workflow-output:{run}/{name}"),
        StorageError::Integrity
    );
    let mut record = OutputVersion {
        schema_version: 1,
        run_id: run,
        generation,
        base_generation,
        inputs,
        stage_execution_id: row.try_get("stage_execution_id")?,
        agent_execution_id: row.try_get("agent_execution_id")?,
        stage_id: row.try_get("stage_id")?,
        iteration: row.try_get("iteration")?,
        attempt_number: row.try_get("attempt_number")?,
        name: name.to_owned(),
        sha256: body.sha256.clone(),
        content: String::new(),
    };
    let backend: &str = row.try_get("backend")?;
    ensure!(
        backend == review_storage::POSTGRES_BACKEND,
        StorageError::Integrity
    );
    if review && backend == review_storage::POSTGRES_BACKEND {
        let location = location(&row, body)?;
        if content {
            let pg=owner.pg.clone();
            let bytes = candidates::read_postgres(&pg, run, name, &location).await?;
            review_storage::body_cache::remember(&owner.body_root, body, &bytes)?;
            record.content = String::from_utf8(bytes).map_err(|_| StorageError::Integrity)?;
        }
    } else if content {
        record.content = objects::OwnedRead::from_postgres(
            body.sha256.clone(),
            body.size_bytes,
            row.try_get("body")?,
            owner.object_root.clone(),
        )?
        .read_detached()
        .await?;
    }
    Ok(Read::Settled(Some(record)))
}

fn location(
    row: &PgRow,
    body: &review_storage::bodies::BodyRef,
) -> Result<candidates::AcceptedLocation> {
    let id: String = row.try_get("candidate_id")?;
    ensure!(
        row.try_get::<Option<&str>, _>("location_id")? == Some(id.as_str())
            && row.try_get::<&str, _>("access_scope_id")? == body.access_scope_id
            && row.try_get::<&str, _>("location_hash")? == body.sha256
            && row.try_get::<i64, _>("location_size")? == body.size_bytes
            && row.try_get::<&str, _>("mime_type")? == body.mime_type,
        StorageError::Integrity
    );
    Ok(candidates::AcceptedLocation {
        candidate_id: id,
        manifest_hash: row.try_get("manifest_hash")?,
        reference: body.clone(),
    })
}
