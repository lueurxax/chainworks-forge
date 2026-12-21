use super::{decisions::fragment_from_row, Publication};
use chrono::Utc;
use sqlx::{PgConnection, Row};

pub(super) async fn write_candidate(
    conn: &mut PgConnection,
    repository: &sqlx::PgPool,
    publication: &Publication<'_>,
) -> Result<(), sqlx::Error> {
    let candidate = &publication.candidate;
    #[cfg(test)]
    if let Some(gate) = super::physical_pause::take(&candidate.manifest.run_id) {
        gate.suspend().await;
    }
    super::lock_candidate(&mut *conn, &candidate.candidate_id).await?;
    #[cfg(test)]
    if let Some(gate) = super::physical_pause::take(&format!("locked:{}", candidate.manifest.run_id)) {
        gate.suspend().await;
    }
    if !super::super::candidates::live_publication_lease(
        repository,
        Some(&mut *conn),
        candidate,
        Utc::now().timestamp_millis(),
    )
    .await?
    {
        return Err(sqlx::Error::Protocol(
            "expired candidate materialization".into(),
        ));
    }
    write_locked(conn,publication).await?;
    #[cfg(test)]
    if let Some(gate) = super::physical_pause::take(&format!("written:{}", candidate.manifest.run_id)) {
        gate.suspend().await;
    }
    Ok(())
}

pub(super) async fn write_owned(
    conn:&mut PgConnection,
    owner:&crate::session_store::Store,
    publication:&Publication<'_>,
)->Result<(),sqlx::Error> {
    let candidate=&publication.candidate;
    super::lock_candidate(&mut *conn,&candidate.candidate_id).await?;
    if !super::super::candidates::confirm_lease(owner,conn,candidate).await? {
        return Err(sqlx::Error::Protocol("expired candidate materialization".into()));
    }
    write_locked(conn,publication).await
}

async fn write_locked(
    conn: &mut PgConnection,
    publication: &Publication<'_>,
) -> Result<(), sqlx::Error> {
    let candidate = &publication.candidate;
    let manifest = &candidate.manifest;
    let id = &candidate.candidate_id;
    let incomplete = || sqlx::Error::Protocol("incomplete candidate".into());
    let mut outputs = Vec::with_capacity(manifest.remote_outputs.len());
    for name in &manifest.remote_outputs {
        let reference = manifest.outputs.get(name).ok_or_else(incomplete)?;
        let bytes = publication.outputs.get(name).ok_or_else(incomplete)?;
        outputs.push((name, reference, bytes.as_ref()));
    }
    let mut decisions = Vec::with_capacity(manifest.decisions.len());
    for (key, fragment) in &manifest.decisions {
        let bytes = publication.decision_bytes.get(key).ok_or_else(incomplete)?;
        decisions.push((key, fragment, bytes.as_slice()));
    }

    // One statement for the common case. Keep each packet bounded and never
    // update a conflicting row. The next statement reads the actual database
    // state, including pre-existing rows and the effects of AFTER triggers.
    let mut batches = outputs.chunks(500);
    let mut fragments = decisions.chunks(500);
    let mut first = true;
    while first || batches.len() != 0 || fragments.len() != 0 {
        let mut sql = sqlx::QueryBuilder::<sqlx::Postgres>::new("WITH ");
        if first {
            sql.push("candidate AS (INSERT INTO public.review_storage_candidates
                (candidate_id,run_id,request_hash,manifest_hash,manifest_json,created_at) ");
            sql.push_values([id], |mut b, id| {
                b.push_bind(id)
                    .push_bind(&manifest.run_id)
                    .push_bind(&candidate.request_hash)
                    .push_bind(&candidate.manifest_hash)
                    .push_bind(&publication.manifest_json)
                    .push_bind(Utc::now().timestamp_millis());
            });
            sql.push(" ON CONFLICT(candidate_id) DO NOTHING)");
        }
        let batch = batches.next();
        if let Some(chunk) = batch {
            if first {
                sql.push(", ");
            }
            sql.push("outputs AS (INSERT INTO public.review_storage_outputs
                (candidate_id,name,access_scope_id,sha256,size_bytes,mime_type,body) ");
            sql.push_values(chunk, |mut b, (name, reference, bytes)| {
                b.push_bind(id)
                    .push_bind(*name)
                    .push_bind(&reference.access_scope_id)
                    .push_bind(&reference.sha256)
                    .push_bind(reference.size_bytes)
                    .push_bind(&reference.mime_type)
                    .push_bind(*bytes);
            });
            sql.push(" ON CONFLICT(candidate_id,name) DO NOTHING)");
        }
        if let Some(chunk) = fragments.next() {
            if first || batch.is_some() {
                sql.push(", ");
            }
            sql.push("decisions AS (INSERT INTO public.review_storage_decisions
                (candidate_id,fragment_id,output_name,decision_id,selector,source_sha256,
                 access_scope_id,sha256,size_bytes,mime_type,body) ");
            sql.push_values(chunk, |mut b, (key, fragment, bytes)| {
                b.push_bind(id)
                    .push_bind(*key)
                    .push_bind(&fragment.output_name)
                    .push_bind(&fragment.decision_id)
                    .push_bind(&fragment.selector)
                    .push_bind(&fragment.source_sha256)
                    .push_bind(&fragment.body.access_scope_id)
                    .push_bind(&fragment.body.sha256)
                    .push_bind(fragment.body.size_bytes)
                    .push_bind(&fragment.body.mime_type)
                    .push_bind(*bytes);
            });
            sql.push(" ON CONFLICT(candidate_id,fragment_id) DO NOTHING)");
        }
        sql.push(" SELECT 1").build().execute(&mut *conn).await?;
        first = false;
    }
    verify_locked(conn, publication).await
}

async fn verify_locked(
    conn: &mut PgConnection,
    publication: &Publication<'_>,
) -> Result<(), sqlx::Error> {
    let candidate = &publication.candidate;
    let manifest = &candidate.manifest;
    // Do not join the large manifest to every body or multiply output and
    // decision sets. Each primary key must match exactly one expected row.
    let rows = sqlx::query(
        "SELECT run_id,request_hash,manifest_hash,manifest_json,
                NULL::text AS name,NULL::text AS fragment_id,NULL::text AS output_name,
                NULL::text AS decision_id,NULL::text AS selector,NULL::text AS source_sha256,
                NULL::text AS access_scope_id,NULL::text AS sha256,NULL::bigint AS size_bytes,
                NULL::text AS mime_type,NULL::bytea AS body
           FROM public.review_storage_candidates WHERE candidate_id=$1
         UNION ALL
         SELECT NULL,NULL,NULL,NULL,name,NULL,NULL,NULL,NULL,NULL,
                access_scope_id,sha256,size_bytes,mime_type,body
           FROM public.review_storage_outputs WHERE candidate_id=$1
         UNION ALL
         SELECT NULL,NULL,NULL,NULL,NULL,fragment_id,output_name,decision_id,selector,source_sha256,
                access_scope_id,sha256,size_bytes,mime_type,body
           FROM public.review_storage_decisions WHERE candidate_id=$1",
    )
    .bind(&candidate.candidate_id)
    .fetch_all(conn)
    .await?;
    let mut counts = (0, 0, 0);
    for row in rows {
        if let Some(name) = row.try_get::<Option<&str>, _>("name")? {
            let conflict = || sqlx::Error::Protocol("immutable output conflict".into());
            let reference = manifest.outputs.get(name).ok_or_else(conflict)?;
            let bytes = publication.outputs.get(name).ok_or_else(conflict)?;
            if row.try_get::<&str, _>("access_scope_id")? != reference.access_scope_id
                || row.try_get::<&str, _>("mime_type")? != reference.mime_type
                || row.try_get::<&str, _>("sha256")? != reference.sha256
                || row.try_get::<i64, _>("size_bytes")? != reference.size_bytes
                || row.try_get::<&[u8], _>("body")? != bytes.as_ref()
            {
                return Err(conflict());
            }
            counts.1 += 1;
        } else if let Some(key) = row.try_get::<Option<&str>, _>("fragment_id")? {
            let conflict = || sqlx::Error::Protocol("immutable decision conflict".into());
            let fragment = manifest.decisions.get(key).ok_or_else(conflict)?;
            let bytes = publication.decision_bytes.get(key).ok_or_else(conflict)?;
            if fragment_from_row(&row)? != *fragment
                || row.try_get::<&[u8], _>("body")? != bytes.as_slice()
            {
                return Err(conflict());
            }
            counts.2 += 1;
        } else {
            if row.try_get::<&str, _>("run_id")? != manifest.run_id
                || row.try_get::<&str, _>("request_hash")? != candidate.request_hash
                || row.try_get::<&str, _>("manifest_hash")? != candidate.manifest_hash
                || row.try_get::<&str, _>("manifest_json")? != publication.manifest_json
            {
                return Err(sqlx::Error::Protocol("immutable candidate conflict".into()));
            }
            counts.0 += 1;
        }
    }
    if counts != (1, manifest.remote_outputs.len(), manifest.decisions.len()) {
        return Err(sqlx::Error::Protocol("incomplete candidate readback".into()));
    }
    Ok(())
}
