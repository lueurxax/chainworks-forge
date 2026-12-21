//! Direct private preparation in an execution store. The native transaction
//! serializes these changes with the local policy and maintenance writer.
//! Route, backup, pin and collection checks use the confirmed guard records.

use super::{
    bounded, native, Manifest, PreparedCandidate, Route, StorageError, CANDIDATE_LEASE_MS,
    POSTGRES_BACKEND,
};
use crate::{
    evidence_spool::sha256_hex,
    review_storage::{REMOTE_DEADLINE},
    session_store::Store,
};
use anyhow::{ensure, Result};
use chrono::Utc;
use serde_json::json;
use sqlx::{PgConnection, Row};

pub(super) struct Reservation<'a> {
    pub route: &'a Route,
    pub manifest: &'a Manifest,
    pub key: &'a str,
    pub request_hash: &'a str,
    pub manifest_hash: &'a str,
    pub manifest_json: &'a str,
}

impl Reservation<'_> {
    pub(super) async fn reserve(&self, mut tx: native::Tx) -> Result<String> {
        ensure!(
            self.route.run_id == self.manifest.run_id && self.route.state == "active",
            StorageError::RouteChanged
        );
        let checks = Checks {
            manifest: self.manifest,
            manifest_json: self.manifest_json,
            route_epoch: self.route.epoch,
            route_backend: Some(&self.route.backend),
            candidate: None,
        };
        let fences = bounded(checks.read(&mut tx.pg, &tx.id, None)).await?;
        ensure!(fences.routed, StorageError::RouteChanged);
        ensure!(!fences.collecting, StorageError::CandidateExpired);
        ensure!(self.request_hash.len() == 64, StorageError::Integrity);
        let id = match self.insert(&mut tx).await? {
            Some(id) => id,
            None => self.resume(&mut tx).await?,
        };
        tx.commit(None).await?;
        Ok(id)
    }

    /// Keep the candidate, expiry index and every scoped object reference in
    /// one statement. UNION deduplicates shared outputs and decision fragments.
    async fn insert(&self, tx: &mut native::Tx) -> Result<Option<String>> {
        let id = uuid::Uuid::new_v4().to_string();
        Ok(bounded(
            sqlx::query_scalar(
                "WITH inserted AS (
               INSERT INTO public.publication_candidates
                   (store_id,candidate_id,run_id,route_epoch,expected_generation,idempotency_key,
                    request_hash,manifest_hash,lease_until_ms,state,manifest_json,gc_retry_after_ms)
               VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,'reserved',$10,$9)
               ON CONFLICT(store_id,run_id,idempotency_key) DO NOTHING
               RETURNING store_id,candidate_id,manifest_json
             ), linked AS (
               INSERT INTO public.publication_candidate_objects
                   (store_id,candidate_id,access_scope_id,sha256)
               SELECT i.store_id,i.candidate_id,o.scope,o.hash FROM inserted i
                CROSS JOIN LATERAL (
                    SELECT value->>'access_scope_id',value->>'sha256'
                      FROM jsonb_each(i.manifest_json::jsonb->'outputs')
                    UNION
                    SELECT value->'body'->>'access_scope_id',value->'body'->>'sha256'
                      FROM jsonb_each(i.manifest_json::jsonb->'decisions')
                ) o(scope,hash)
             )
             SELECT candidate_id FROM inserted",
            )
            .bind(&tx.id)
            .bind(&id)
            .bind(&self.manifest.run_id)
            .bind(self.route.epoch)
            .bind(self.manifest.expected_generation)
            .bind(self.key)
            .bind(self.request_hash)
            .bind(self.manifest_hash)
            .bind(Utc::now().timestamp_millis() + CANDIDATE_LEASE_MS)
            .bind(self.manifest_json)
            .fetch_optional(&mut *tx.pg),
        )
        .await?)
    }

    /// The original operation survives physical cleanup. Only a change of
    /// route epoch can replace its identity, and only before acceptance.
    async fn resume(&self, tx: &mut native::Tx) -> Result<String> {
        let prior = bounded(
            sqlx::query(
                "SELECT c.candidate_id,c.route_epoch,c.request_hash,c.manifest_hash,c.state,c.manifest_json,
                   (SELECT g.facts->>'state' FROM public.publication_guards g
                    WHERE g.store_id=c.store_id AND g.relation='review_storage_cleanup'
                      AND g.identity=c.candidate_id) AS cleanup,
                   EXISTS(SELECT 1 FROM public.publication_guards g
                    WHERE g.store_id=c.store_id AND g.relation='review_storage_reader_pins'
                      AND g.facts->>'candidate_id'=c.candidate_id
                      AND (g.facts->>'expires_at_ms')::bigint>$4) AS pinned
               FROM public.publication_candidates c
              WHERE c.store_id=$1 AND c.run_id=$2 AND c.idempotency_key=$3 FOR UPDATE OF c",
            )
            .bind(&tx.id)
            .bind(&self.manifest.run_id)
            .bind(self.key)
            .bind(Utc::now().timestamp_millis())
            .fetch_optional(&mut *tx.pg),
        )
        .await?
        .ok_or(StorageError::Integrity)?;
        let id: String = prior.try_get("candidate_id")?;
        let cleanup: Option<&str> = prior.try_get("cleanup")?;
        let pinned: bool = prior.try_get("pinned")?;
        ensure!(cleanup != Some("deleting"), StorageError::CandidateExpired);
        ensure!(
            prior.try_get::<&str, _>("request_hash")? == self.request_hash,
            crate::repos::workflow_outputs::OutputError::IdempotencyConflict
        );
        let state: &str = prior.try_get("state")?;
        let old_json: &str = prior.try_get("manifest_json")?;
        let hash: &str = prior.try_get("manifest_hash")?;
        ensure!(
            sha256_hex(old_json.as_bytes()) == hash,
            StorageError::Integrity
        );
        if prior.try_get::<i64, _>("route_epoch")? != self.route.epoch {
            ensure!(state != "accepted", StorageError::RouteChanged);
            ensure!(!pinned, StorageError::CandidateExpired);
            return self.displace(tx, &id, old_json).await;
        }
        ensure!(
            hash == self.manifest_hash && old_json == self.manifest_json,
            StorageError::Integrity
        );
        if state == "accepted" {
            return Ok(id);
        }
        let deleted = cleanup == Some("deleted");
        ensure!(
            state != "discarded" || deleted,
            StorageError::CandidateExpired
        );
        if deleted {
            tx.retire_cleanup(&id);
        }
        let count=bounded(sqlx::query(
            "UPDATE public.publication_candidates
                SET lease_until_ms=$3,gc_retry_after_ms=$3,
                    state=CASE WHEN state='discarded' THEN 'reserved' ELSE state END
              WHERE store_id=$1 AND candidate_id=$2 AND state IN ('reserved','prepared','discarded')")
             .bind(&tx.id).bind(&id).bind(Utc::now().timestamp_millis()+CANDIDATE_LEASE_MS)
             .execute(&mut *tx.pg)).await?.rows_affected();
        ensure!(count == 1, StorageError::CandidateExpired);
        Ok(id)
    }

    async fn displace(&self, tx: &mut native::Tx, id: &str, old_json: &str) -> Result<String> {
        let displaced: Manifest = serde_json::from_str(old_json)?;
        bounded(
            sqlx::query(
                "DELETE FROM public.publication_candidate_objects
                WHERE store_id=$1 AND candidate_id=$2",
            )
            .bind(&tx.id)
            .bind(id)
            .execute(&mut *tx.pg),
        )
        .await?;
        let count = bounded(
            sqlx::query(
                "DELETE FROM public.publication_candidates c
                WHERE c.store_id=$1 AND c.candidate_id=$2 AND c.state<>'accepted'
                  AND NOT EXISTS(SELECT 1 FROM public.publication_acceptances a
                      WHERE a.store_id=c.store_id AND a.candidate_id=c.candidate_id)",
            )
            .bind(&tx.id)
            .bind(id)
            .execute(&mut *tx.pg),
        )
        .await?
        .rows_affected();
        ensure!(count == 1, StorageError::CandidateExpired);
        let next = self.insert(tx).await?.ok_or(StorageError::Integrity)?;
        ensure!(displaced.backend==POSTGRES_BACKEND && self.route.backend==POSTGRES_BACKEND,StorageError::Integrity);
        tx.displace(id,&old_json);
        Ok(next)
    }
}

#[derive(sqlx::FromRow)]
struct Fences {
    routed: bool,
    collecting: bool,
    leased: bool,
}

impl Fences {
    fn active(&self) -> bool {
        self.routed && !self.collecting && self.leased
    }
}

struct Checks<'a> {
    manifest: &'a Manifest,
    manifest_json: &'a str,
    route_epoch: i64,
    route_backend: Option<&'a str>,
    candidate: Option<&'a PreparedCandidate>,
}

impl<'a> Checks<'a> {
    fn for_candidate(candidate: &'a PreparedCandidate, manifest_json: &'a str) -> Self {
        Self {
            manifest: &candidate.manifest,
            manifest_json,
            route_epoch: candidate.route_epoch,
            route_backend: None,
            candidate: Some(candidate),
        }
    }

    /// A physical producer must also prove the lease and owner on its own
    /// connection. Reservation and renewal already hold the owner's native
    /// transaction and compare the candidate in the mutation itself.
    ///
    /// Drive active lookups by candidate_id (publication_active_lease).
    /// Both store and run are non-null scope checks. Keep them as residual
    /// predicates here, on renewal and on preparation. A newly populated
    /// store may look empty to the planner, which can otherwise choose
    /// the store prefix of the idempotency index and visit every old key.
    async fn read(
        &self,
        conn: &mut PgConnection,
        store_id: &str,
        producer: Option<(&Store, i64)>,
    ) -> Result<Fences, sqlx::Error> {
        sqlx::query_as(
            "SELECT EXISTS(
               SELECT 1 FROM public.publication_guards r
                WHERE r.store_id=$1 AND r.relation='review_storage_routes' AND r.identity=$2
                  AND r.facts->>'run_id'=$2 AND (r.facts->>'epoch')::bigint=$3
                  AND r.facts->>'state'='active'
                  AND NOT EXISTS(SELECT 1 FROM public.publication_guards q
                                  WHERE q.store_id=$1 AND q.relation='review_source_quarantine')
                  AND ($4::text IS NULL OR r.facts->>'backend'=$4)
                  AND ($5<>'postgresql_v1' OR
                     (r.facts->>'backend'='postgresql_v1' AND NOT EXISTS(
                       SELECT 1 FROM public.publication_guards b
                        WHERE b.store_id=$1 AND b.relation='review_storage_backup_windows'
                          AND b.facts->>'state' IN ('backup_freezing','capturing','verifying'))))
             ) AS routed,
             (EXISTS(SELECT 1 FROM public.publication_guards g
                  WHERE g.store_id=$1 AND g.relation='review_storage_cleanup'
                    AND g.identity=$6 AND g.facts->>'state'='deleting')
              OR EXISTS(SELECT 1 FROM public.publication_guards g
                  WHERE g.store_id=$1 AND g.relation='review_storage_cleanup_objects'
                    AND g.facts->>'state'='deleting'
                    AND (g.facts->>'access_scope_id',g.facts->>'sha256') IN (
                      SELECT value->>'access_scope_id',value->>'sha256'
                        FROM jsonb_each($7::text::jsonb->'outputs')
                      UNION ALL
                      SELECT value->'body'->>'access_scope_id',value->'body'->>'sha256'
                        FROM jsonb_each($7::text::jsonb->'decisions')))) AS collecting,
             ($8::text IS NULL OR EXISTS(
               SELECT 1 FROM public.session_stores s
                JOIN public.execution_frontiers f USING(store_id)
                JOIN public.publication_candidates c ON c.store_id IS NOT DISTINCT FROM s.store_id
                WHERE s.store_id=$1 AND s.import_sha256=$8 AND c.candidate_id=$6
                  AND c.run_id IS NOT DISTINCT FROM $2 AND c.route_epoch=$3 AND c.request_hash=$9 AND c.manifest_hash=$10
                  AND c.state IN ('reserved','prepared') AND c.lease_until_ms>$11
                  AND c.manifest_json=$7 AND c.expected_generation=$12 AND f.applied_seq>=$13
             )) AS leased",
        )
        .bind(store_id)
        .bind(&self.manifest.run_id)
        .bind(self.route_epoch)
        .bind(self.route_backend)
        .bind(&self.manifest.backend)
        .bind(self.candidate.map(|c| c.candidate_id.as_str()))
        .bind(self.manifest_json)
        .bind(producer.map(|(owner, _)| owner.digest.as_str()))
        .bind(self.candidate.map(|c| c.request_hash.as_str()))
        .bind(self.candidate.map(|c| c.manifest_hash.as_str()))
        .bind(producer.map(|(_, through)| through.max(Utc::now().timestamp_millis())))
        .bind(self.manifest.expected_generation)
        .bind(producer.map(|(owner, _)| owner.execution_confirmed()))
        .fetch_one(conn)
        .await
    }
}

fn exact_manifest(candidate: &PreparedCandidate) -> Result<String> {
    let json = serde_json::to_string(&candidate.manifest)?;
    ensure!(
        sha256_hex(json.as_bytes()) == candidate.manifest_hash,
        StorageError::Integrity
    );
    Ok(json)
}

pub(super) async fn verify_fences(
    tx: &mut native::Tx,
    candidate: &PreparedCandidate,
) -> Result<()> {
    let manifest = exact_manifest(candidate)?;
    let checks = Checks::for_candidate(candidate, &manifest);
    let fences = bounded(checks.read(&mut tx.pg, &tx.id, None)).await?;
    ensure!(!fences.collecting, StorageError::CandidateExpired);
    ensure!(fences.active(), StorageError::RouteChanged);
    Ok(())
}

/// A producer already holds the physical advisory lock. Reuse its exact
/// connection to check the owning store and candidate, including on pools
/// with a single connection or a mismatched physical database.
pub(super) async fn live(
    producer: Option<&mut PgConnection>,
    owner: &Store,
    candidate: &PreparedCandidate,
    through: i64,
) -> Result<bool, sqlx::Error> {
    if candidate.manifest.backend != POSTGRES_BACKEND {
        return Ok(false);
    }
    let manifest = exact_manifest(candidate)
        .map_err(|_| sqlx::Error::Protocol("candidate manifest mismatch".into()))?;
    tokio::time::timeout(REMOTE_DEADLINE, async {
        let mut acquired;
        let conn = match producer {
            Some(conn) => conn,
            None => {
                acquired = owner.pg.acquire().await?;
                &mut *acquired
            }
        };
        let fences = Checks::for_candidate(candidate, &manifest)
            .read(conn, &owner.id, Some((owner, through)))
            .await?;
        Ok(fences.active())
    })
    .await
    .map_err(|_| sqlx::Error::PoolTimedOut)?
}

pub(super) async fn renew(mut tx: native::Tx, candidate: &PreparedCandidate) -> Result<()> {
    let manifest = exact_manifest(candidate)?;
    let checks = Checks::for_candidate(candidate, &manifest);
    let fences = bounded(checks.read(&mut tx.pg, &tx.id, None)).await?;
    ensure!(fences.active(), StorageError::CandidateExpired);
    let now = Utc::now().timestamp_millis();
    let count = bounded(
        sqlx::query(
            "UPDATE public.publication_candidates SET lease_until_ms=$7,gc_retry_after_ms=$7
          WHERE candidate_id=$2 AND store_id IS NOT DISTINCT FROM $1 AND run_id IS NOT DISTINCT FROM $3 AND route_epoch=$4
            AND request_hash=$5 AND manifest_hash=$6 AND lease_until_ms>$8
            AND state IN ('reserved','prepared') AND manifest_json=$9",
        )
        .bind(&tx.id)
        .bind(&candidate.candidate_id)
        .bind(&candidate.manifest.run_id)
        .bind(candidate.route_epoch)
        .bind(&candidate.request_hash)
        .bind(&candidate.manifest_hash)
        .bind(now + CANDIDATE_LEASE_MS)
        .bind(now)
        .bind(manifest)
        .execute(&mut *tx.pg),
    )
    .await?
    .rows_affected();
    ensure!(count == 1, StorageError::CandidateExpired);
    tx.commit(None).await?;
    Ok(())
}

pub(super) async fn mark_prepared(mut tx: native::Tx, candidate: &PreparedCandidate) -> Result<()> {
    let manifest = exact_manifest(candidate)?;
    let checks = Checks::for_candidate(candidate, &manifest);
    let writable = bounded(checks.read(&mut tx.pg, &tx.id, None))
        .await?
        .active();
    // Only the active branch can use the partial lease index. An accepted
    // replay still needs the full (store_id, candidate_id) primary key.
    let marked: bool = bounded(
        sqlx::query_scalar(
            "WITH prepared AS (
           UPDATE public.publication_candidates SET state='prepared'
            WHERE candidate_id=$2 AND store_id IS NOT DISTINCT FROM $1 AND run_id IS NOT DISTINCT FROM $3 AND route_epoch=$4
              AND request_hash=$5 AND manifest_hash=$6 AND lease_until_ms>$7
              AND state IN ('reserved','prepared') AND $8 AND manifest_json=$9 RETURNING candidate_id
         )
         SELECT EXISTS(SELECT 1 FROM prepared) OR EXISTS(
           SELECT 1 FROM public.publication_candidates WHERE store_id=$1 AND candidate_id=$2
              AND run_id IS NOT DISTINCT FROM $3 AND route_epoch=$4 AND request_hash=$5 AND manifest_hash=$6
              AND state='accepted' AND manifest_json=$9)",
        )
        .bind(&tx.id)
        .bind(&candidate.candidate_id)
        .bind(&candidate.manifest.run_id)
        .bind(candidate.route_epoch)
        .bind(&candidate.request_hash)
        .bind(&candidate.manifest_hash)
        .bind(Utc::now().timestamp_millis())
        .bind(writable)
        .bind(manifest)
        .fetch_one(&mut *tx.pg),
    )
    .await?;
    ensure!(marked, StorageError::RouteChanged);
    tx.commit(None).await?;
    Ok(())
}
