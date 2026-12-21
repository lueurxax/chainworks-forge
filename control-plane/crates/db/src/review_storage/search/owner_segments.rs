//! Accepted publication metadata and its immutable bytes share one owner snapshot.
//! The operator's route and candidate cannot be retired until the read finishes.
use super::{Segment, append_segments, sha256_hex};
use crate::{
    review_storage::{
        POSTGRES_BACKEND, StorageError, candidates::Manifest,
        decisions::fragment_from_row, is_review_output,
    },
    session_store::Store,
};
use anyhow::{Result, ensure};
use domain::ids::RunId;
use sqlx::{PgConnection, PgPool, Row};
use std::collections::{BTreeMap, BTreeSet};

/// Native settlements have an independent terminal receipt. Coupled publications
/// use the same acceptance and manifest, without an agent settlement row.
async fn accepted(
    conn: &mut PgConnection,
    store: &Store,
    run: &str,
    generation: i64,
    candidate: &str,
    required_state: &str,
) -> Result<Manifest> {
    // Capture the minimum frontier before lock_pg opens the transaction snapshot.
    let confirmed = store.execution_confirmed();
    store.lock_pg(conn).await?;
    let row = sqlx::query(
        r#"SELECT c.manifest_json, c.manifest_hash, g.inputs_json,g.base_generation,
              (r.facts->>'epoch')::bigint > c.route_epoch AS transferred,
              b.candidate_id IS NOT NULL AS durable,
              (SELECT COUNT(*) FROM public.publication_locations l
               WHERE l.store_id=$1 AND l.run_id=$2 AND l.generation=$3) AS locations,
              (SELECT COUNT(*) FROM public.publication_decisions d
               WHERE d.store_id=$1 AND d.run_id=$2 AND d.generation=$3) AS fragments,
              ARRAY(SELECT name FROM public.workflow_output_absences
               WHERE store_id=$1 AND run_id=$2 AND generation=$3 ORDER BY name COLLATE "C") AS absent
         FROM public.publication_acceptances a
         JOIN public.workflow_output_generations g USING(store_id,run_id,generation)
         JOIN public.execution_frontiers f USING(store_id)
         JOIN public.publication_candidates c ON c.store_id=a.store_id AND c.candidate_id=a.candidate_id
              AND c.run_id=a.run_id AND c.state='accepted' AND c.route_epoch=a.route_epoch
              AND c.manifest_hash=a.manifest_hash AND c.request_hash=a.request_hash
              AND c.expected_generation=g.base_generation AND c.idempotency_key=g.idempotency_key
         JOIN public.publication_guards r ON r.store_id=a.store_id AND r.identity=a.run_id
              AND r.relation='review_storage_routes' AND r.facts->>'run_id'=a.run_id
              AND r.facts->>'state'=$6 AND r.facts->>'backend'='postgresql_v1'
              AND (r.facts->>'epoch')::bigint>=c.route_epoch
         JOIN public.publication_guards u ON u.store_id=a.store_id AND u.identity=a.run_id
              AND u.relation='runs' AND u.facts->>'id'=a.run_id
         LEFT JOIN public.review_storage_candidates b ON b.candidate_id=c.candidate_id
              AND b.run_id=c.run_id AND b.request_hash=c.request_hash
              AND b.manifest_hash=c.manifest_hash AND b.manifest_json=c.manifest_json
         LEFT JOIN public.publication_settlements z ON z.store_id=g.store_id
              AND z.run_id=g.run_id AND z.generation=g.generation
         WHERE a.store_id=$1 AND a.run_id=$2 AND a.generation=$3 AND a.candidate_id=$4
           AND f.applied_seq>=$5 AND a.request_hash=g.request_hash
           AND a.receipt_json::jsonb=JSONB_BUILD_OBJECT('schema_version',1,'run_id',a.run_id,
              'generation',a.generation,'candidate_id',c.candidate_id,'manifest_hash',c.manifest_hash,
              'accepted_at_ms',a.accepted_at_ms)
           AND (z.store_id IS NULL OR (z.agent_execution_id=g.agent_execution_id
              AND z.terminal->'claim'->>'run_id'=g.run_id
              AND z.terminal->'claim'->>'stage_execution_id'=g.stage_execution_id
              AND z.terminal->'claim'->>'agent_execution_id'=g.agent_execution_id
              AND z.terminal->'publication'->>'candidate_id'=a.candidate_id
              AND z.terminal->'publication'->>'manifest_hash'=a.manifest_hash
              AND z.terminal->'publication'->>'request_hash'=g.request_hash
              AND z.terminal->'publication'->'absences'=c.manifest_json::jsonb->'absences'
              AND JSONB_ARRAY_LENGTH(z.terminal->'publication'->'versions')=
                  (SELECT COUNT(*) FROM public.workflow_output_versions
                   WHERE store_id=$1 AND run_id=$2 AND generation=$3)
              AND COALESCE((SELECT JSONB_AGG(TO_JSONB(i)-'store_id'-'run_id'-'generation'
                   ORDER BY i.name COLLATE "C") FROM public.workflow_output_input_provenance i
                   WHERE i.store_id=$1 AND i.run_id=$2 AND i.generation=$3),'[]'::jsonb)
                  =z.terminal->'publication'->'provenance'))
           AND NOT EXISTS (SELECT 1 FROM public.publication_guards q WHERE q.store_id=$1
               AND (q.relation='review_source_quarantine'
                 OR (q.relation='review_storage_cleanup' AND q.identity=$4 AND q.facts->>'state'='deleting')
                 OR (q.relation='review_storage_cleanup_objects' AND q.facts->>'state'='deleting'
                   AND (q.facts->>'access_scope_id',q.facts->>'sha256') IN (
                     SELECT value->>'access_scope_id',value->>'sha256'
                     FROM jsonb_each(c.manifest_json::jsonb->'outputs')
                     UNION ALL SELECT value->'body'->>'access_scope_id',value->'body'->>'sha256'
                     FROM jsonb_each(c.manifest_json::jsonb->'decisions')))))
           AND NOT EXISTS (SELECT 1 FROM JSONB_EACH(c.manifest_json::jsonb->'sources') src
              WHERE NOT EXISTS (SELECT 1 FROM public.workflow_output_versions v
                  WHERE v.store_id=$1 AND v.run_id=$2 AND v.name=src.key
                    AND v.generation=(src.value->>'generation')::bigint
                    AND v.generation<=g.base_generation AND v.sha256=src.value->>'sha256'))
         FOR SHARE OF r,c"#,
    )
    .bind(&store.id).bind(run).bind(generation).bind(candidate).bind(confirmed).bind(required_state)
    .fetch_optional(conn).await?.ok_or(StorageError::Integrity)?;
    let raw: &str = row.try_get("manifest_json")?;
    ensure!(
        sha256_hex(raw.as_bytes()) == row.try_get::<&str, _>("manifest_hash")?,
        StorageError::Integrity
    );
    let manifest: Manifest = serde_json::from_str(raw).map_err(|_| StorageError::Integrity)?;
    let inputs: Vec<String> = serde_json::from_str(row.try_get("inputs_json")?)?;
    let reviews: BTreeSet<_> = manifest
        .outputs
        .keys()
        .filter(|n| is_review_output(n))
        .cloned()
        .collect();
    let remote = !reviews.is_empty() || !manifest.decisions.is_empty();
    ensure!(
        manifest.schema_version == 1
            && manifest.run_id == run
            && manifest.expected_generation == row.try_get::<i64, _>("base_generation")?
            && manifest.inputs == inputs
            && manifest.absences == row.try_get::<Vec<String>, _>("absent")?
            && manifest
                .absences
                .iter()
                .all(|n| !manifest.outputs.contains_key(n))
            && reviews.len() as i64 == row.try_get::<i64, _>("locations")?
            && manifest.decisions.len() as i64 == row.try_get::<i64, _>("fragments")?
            && (!remote || row.try_get::<bool, _>("durable")?),
        StorageError::Integrity
    );
    // Transfer retains the original manifest. It still requires a complete
    // set of current PostgreSQL locations and verified remote bodies.
    ensure!(
        manifest.backend==POSTGRES_BACKEND && reviews==manifest.remote_outputs,
        StorageError::Integrity
    );
    Ok(manifest)
}

async fn fragments(
    conn: &mut PgConnection,
    store: &Store,
    run: &str,
    generation: i64,
    candidate: &str,
    manifest: &Manifest,
) -> Result<BTreeMap<String, Vec<Vec<u8>>>> {
    let mut grouped = BTreeMap::<String, Vec<Vec<u8>>>::new();
    if manifest.decisions.is_empty() {
        return Ok(grouped);
    }
    let rows = sqlx::query(
        r#"SELECT d.fragment_id,b.output_name,b.decision_id,b.selector,b.source_sha256,
                  b.access_scope_id,b.sha256,b.size_bytes,b.mime_type,b.body
           FROM public.publication_decisions d
           JOIN public.review_storage_decisions b ON b.candidate_id=d.candidate_id
             AND b.fragment_id=d.fragment_id AND b.output_name=d.name AND b.decision_id=d.decision_id
             AND b.selector=d.selector AND b.source_sha256=d.source_sha256
             AND b.access_scope_id=d.access_scope_id AND b.sha256=d.sha256
             AND b.size_bytes=d.size_bytes AND b.mime_type=d.mime_type
           WHERE d.store_id=$1 AND d.run_id=$2 AND d.generation=$3 AND d.candidate_id=$4
           ORDER BY d.fragment_id COLLATE "C""#,
    ).bind(&store.id).bind(run).bind(generation).bind(candidate).fetch_all(conn).await?;
    ensure!(
        rows.len() == manifest.decisions.len(),
        StorageError::Integrity
    );
    for row in rows {
        let id: &str = row.try_get("fragment_id")?;
        let fragment = fragment_from_row(&row)?;
        let bytes: Vec<u8> = row.try_get("body")?;
        let source = manifest
            .outputs
            .get(&fragment.output_name)
            .ok_or(StorageError::Integrity)?;
        ensure!(
            manifest.decisions.get(id) == Some(&fragment)
                && source.sha256 == fragment.source_sha256
                && fragment.body.access_scope_id
                    == format!("workflow-decision:{run}/{}/{id}", fragment.output_name)
                && fragment.body.size_bytes == bytes.len() as i64
                && fragment.body.sha256 == sha256_hex(&bytes),
            StorageError::Integrity
        );
        grouped.entry(fragment.output_name).or_default().push(bytes);
    }
    Ok(grouped)
}

async fn read(
    conn: &mut PgConnection,
    store: &Store,
    run: RunId,
    generation: i64,
    candidate: &str,
) -> Result<Vec<Segment>> {
    let key = run.to_string();
    let manifest = accepted(conn, store, &key, generation, candidate, "active").await?;
    let mut decisions = fragments(conn, store, &key, generation, candidate, &manifest).await?;
    let versions = sqlx::query(
        r#"SELECT v.name,v.sha256,o.size_bytes,l.access_scope_id,l.mime_type,b.body
           FROM public.workflow_output_versions v
           JOIN public.workflow_output_objects o ON o.store_id=v.store_id AND o.sha256=v.sha256
           LEFT JOIN public.publication_locations l ON l.store_id=v.store_id AND l.run_id=v.run_id
             AND l.generation=v.generation AND l.name=v.name AND l.candidate_id=$4
             AND l.sha256=v.sha256 AND l.size_bytes=o.size_bytes
           LEFT JOIN public.review_storage_outputs b ON b.candidate_id=l.candidate_id AND b.name=v.name
             AND b.access_scope_id=l.access_scope_id AND b.mime_type=l.mime_type
             AND b.sha256=l.sha256 AND b.size_bytes=l.size_bytes
           LEFT JOIN public.publication_settlements z ON z.store_id=v.store_id
             AND z.run_id=v.run_id AND z.generation=v.generation
           WHERE v.store_id=$1 AND v.run_id=$2 AND v.generation=$3
             AND (o.inline_body IS NULL OR ENCODE(SHA256(DECODE(o.inline_body,'hex')),'hex')=v.sha256)
             AND (z.store_id IS NULL OR EXISTS(
               SELECT 1 FROM JSONB_ARRAY_ELEMENTS(z.terminal->'publication'->'versions') items(x)
               WHERE x->>'name'=v.name AND x->>'sha256'=v.sha256
                 AND (x->>'size_bytes')::bigint=o.size_bytes
                 AND x->>'next_stage_hint' IS NOT DISTINCT FROM v.next_stage_hint
                 AND x->>'next_action_hint' IS NOT DISTINCT FROM v.next_action_hint))
           ORDER BY v.name COLLATE "C""#,
    ).bind(&store.id).bind(&key).bind(generation).bind(candidate).fetch_all(conn).await?;
    ensure!(
        versions.len() == manifest.outputs.len(),
        StorageError::Integrity
    );
    let mut segments = Vec::new();
    for row in versions {
        let name: &str = row.try_get("name")?;
        let reference = manifest.outputs.get(name).ok_or(StorageError::Integrity)?;
        ensure!(
            row.try_get::<&str, _>("sha256")? == reference.sha256
                && row.try_get::<i64, _>("size_bytes")? == reference.size_bytes
                && reference.access_scope_id == format!("workflow-output:{run}/{name}"),
            StorageError::Integrity
        );
        let original = if is_review_output(name) {
            let bytes = row
                .try_get::<Option<&[u8]>, _>("body")?
                .ok_or(StorageError::Missing)?;
            ensure!(
                row.try_get::<&str, _>("access_scope_id")? == reference.access_scope_id
                    && row.try_get::<&str, _>("mime_type")? == reference.mime_type
                    && bytes.len() as i64 == reference.size_bytes
                    && sha256_hex(bytes) == reference.sha256,
                StorageError::Integrity
            );
            Some(bytes)
        } else {
            None
        };
        let fragments = decisions.remove(name).unwrap_or_default();
        if original.is_some() || !fragments.is_empty() {
            append_segments(
                &mut segments,
                run,
                generation,
                name,
                &reference.sha256,
                original,
                &fragments,
            )?;
        }
    }
    ensure!(decisions.is_empty(), StorageError::Integrity);
    Ok(segments)
}

pub(super) async fn build(
    store: &Store,
    pg: &PgPool,
    run: RunId,
    generation: i64,
    candidate: &str,
) -> Result<Vec<Segment>> {
    let mut tx = pg.begin().await?;
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ")
        .execute(&mut *tx)
        .await?;
    let segments = read(&mut tx, store, run, generation, candidate).await?;
    tx.commit().await?;
    Ok(segments)
}

/// Exact accepted reads during verification and transfer. The route and
/// candidate stay locked through body verification, including while a
/// transfer has frozen new writes. Only the historical control owns local bytes.
pub(super) async fn review_body(
    store: &Store,
    run: RunId,
    name: &str,
    generation: i64,
    frontier: &(i64, String),
) -> Result<Option<Vec<u8>>> {
    let key = run.to_string();
    let mut tx = store.pg.begin().await?;
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ")
        .execute(&mut *tx)
        .await?;
    store.lock_pg(&mut tx).await?;
    let (backend, state, candidate): (String, String, String) = sqlx::query_as(
        "SELECT r.facts->>'backend',r.facts->>'state',a.candidate_id
         FROM public.publication_guards r
         JOIN public.publication_acceptances a ON a.store_id=r.store_id AND a.run_id=r.identity
         JOIN public.session_stores s ON s.store_id=r.store_id AND s.import_sha256=$4
         JOIN public.execution_frontiers f ON f.store_id=s.store_id AND f.applied_seq=$5 AND f.token=$6
         WHERE r.store_id=$1 AND r.relation='review_storage_routes' AND r.identity=$2
           AND r.facts->>'run_id'=r.identity AND a.generation=$3
           AND NOT EXISTS (SELECT 1 FROM public.publication_guards q
               WHERE q.store_id=r.store_id AND (q.relation='review_source_quarantine'
                 OR (q.relation='review_storage_cleanup' AND q.identity=a.candidate_id)))
         FOR SHARE OF r,a",
    )
    .bind(&store.id)
    .bind(&key)
    .bind(generation)
    .bind(&store.digest)
    .bind(frontier.0)
    .bind(&frontier.1)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(StorageError::Missing)?;
    ensure!(
        backend == POSTGRES_BACKEND && matches!(state.as_str(), "active" | "freezing"),
        StorageError::RouteChanged
    );
    let manifest = accepted(&mut tx, store, &key, generation, &candidate, &state).await?;
    let body = manifest.outputs.get(name).ok_or(StorageError::Missing)?;
    ensure!(
        body.access_scope_id == format!("workflow-output:{run}/{name}"),
        StorageError::Integrity
    );
    let bytes: Vec<u8> = sqlx::query_scalar(
        "SELECT b.body FROM public.publication_locations l
         JOIN public.workflow_output_versions v USING(store_id,run_id,generation,name)
         JOIN public.workflow_output_objects o ON o.store_id=v.store_id AND o.sha256=v.sha256
         JOIN public.review_storage_outputs b ON b.candidate_id=l.candidate_id AND b.name=l.name
             AND b.access_scope_id=l.access_scope_id AND b.mime_type=l.mime_type
             AND b.sha256=l.sha256 AND b.size_bytes=l.size_bytes
         WHERE l.store_id=$1 AND l.run_id=$2 AND l.generation=$3 AND l.name=$4 AND l.candidate_id=$5
             AND l.sha256=$6 AND v.sha256=l.sha256 AND l.size_bytes=$7 AND o.size_bytes=l.size_bytes
             AND l.mime_type=$8 AND l.access_scope_id=$9",
    )
    .bind(&store.id)
    .bind(key)
    .bind(generation)
    .bind(name)
    .bind(candidate)
    .bind(&body.sha256)
    .bind(body.size_bytes)
    .bind(&body.mime_type)
    .bind(&body.access_scope_id)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(StorageError::Missing)?;
    ensure!(
        bytes.len() as i64 == body.size_bytes && sha256_hex(&bytes) == body.sha256,
        StorageError::Integrity
    );
    tx.commit().await?;
    Ok(Some(bytes))
}
