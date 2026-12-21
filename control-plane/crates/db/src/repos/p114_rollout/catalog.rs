//! A file bundle is visible only after the accepting transaction is durable.
//! The latest accepted generation can precede the requested output frontier.
use crate::{
    evidence_spool::sha256_hex,
    repos::command_journal::postgres::owner,
    review_storage::{bounded, REMOTE_DEADLINE},
    session_store::{authority::native, Store},
};
#[cfg(test)]
use crate::session_store;
use anyhow::{ensure, Context, Result};
use domain::ids::RunId;
use serde_json::Value;
use sqlx::{FromRow, PgPool};

#[derive(Debug, FromRow, serde::Deserialize, PartialEq, Eq)]
pub struct AcceptedCatalog {
    pub generation: i64,
    pub export_root: String,
    pub manifest_sha256: String,
    pub manifest_json: String,
    pub published_at: Option<String>,
}

/// Return the newest accepted bundle at or before the pinned frontier.
pub async fn accepted_at(
    pool: &PgPool,
    run: RunId,
    through: i64,
) -> Result<Option<AcceptedCatalog>> {
    if let Some(store) = owner(pool).await? {
        return accepted_for_owner(&store, run, through).await;
    }
    Ok(sqlx::query_as(
        "SELECT generation,export_root,manifest_sha256,manifest_json,published_at
         FROM p114_native_file_bundles WHERE run_id=$1 AND generation<=$2
         ORDER BY generation DESC LIMIT 1",
    )
    .bind(run.to_string())
    .bind(through)
    .fetch_optional(pool)
    .await?)
}

/// Enumerate accepted runs during startup, including unpublished bundles.
pub async fn accepted_runs(pool: &PgPool) -> Result<Vec<RunId>> {
    if let Some(store) = owner(pool).await? {
        return Ok(read(&store, None, i64::MAX)
            .await?
            .into_iter()
            .map(|(run, _)| run)
            .collect());
    }
    sqlx::query_scalar::<_, String>("SELECT DISTINCT run_id FROM p114_native_file_bundles")
        .fetch_all(pool)
        .await?
        .into_iter()
        .map(|id| Ok(id.parse()?))
        .collect()
}

#[derive(FromRow)]
struct Selection {
    body: Option<String>,
    stage: Option<String>,
    agent: Option<String>,
    base: Option<i64>,
    valid_run: bool,
}

pub(crate) async fn accepted_for_owner(
    store: &Store,
    run: RunId,
    through: i64,
) -> Result<Option<AcceptedCatalog>> {
    let mut rows = read(store, Some(run), through).await?;
    ensure!(rows.len() <= 1, "file_catalog_ambiguous");
    Ok(rows.pop().map(|(_, row)| row))
}

async fn read(
    store: &Store,
    run: Option<RunId>,
    through: i64,
) -> Result<Vec<(RunId, AcceptedCatalog)>> {
    let rows = {
        let _admission =
            tokio::time::timeout(REMOTE_DEADLINE, store.publication_read())
                .await
                .map_err(|_| crate::review_storage::StorageError::Unavailable)
                .context("file_catalog_read_timeout")?;
        native::require_confirmed(store)?;
        let frontier = store.execution_confirmed();
        // Check the composite key as well as the payload. A moved or malformed
        // generation must not disappear behind the frontier or expose an older
        // bundle. Only an available store can return a NULL selection.
        let rows = bounded(sqlx::query_as::<_, Selection>(
            r#"WITH scoped AS (
                 SELECT identity, facts, facts->>'run_id' AS run_id,
                        (facts->>'generation')::bigint AS generation
                 FROM public.publication_guards
                 WHERE store_id=$1 AND relation='control_p114_native_file_bundles'
                   AND ($4::text IS NULL OR facts->>'run_id'=$4 OR STARTS_WITH(identity,'["' || $4 || '",'))
               ), latest AS (
                 SELECT DISTINCT ON (run_id) run_id,generation,facts FROM scoped
                 WHERE generation <= $5 ORDER BY run_id,generation DESC
               )
               SELECT c.facts::text AS body, o.stage_execution_id AS stage,
                      o.agent_execution_id AS agent, o.base_generation AS base,
                      (r.facts->>'id'=c.run_id AND r.facts->'context_valid'='1'::jsonb
                       AND r.facts->'context_version' IN ('null'::jsonb,'"v1"'::jsonb)) IS TRUE AS valid_run
               FROM public.session_stores s JOIN public.execution_frontiers f USING(store_id)
               LEFT JOIN latest c ON TRUE
               LEFT JOIN public.workflow_output_generations o
                 ON o.store_id=s.store_id AND o.run_id=c.run_id AND o.generation=c.generation
               LEFT JOIN public.publication_guards r
                 ON r.store_id=s.store_id AND r.relation='runs' AND r.identity=c.run_id
               WHERE s.store_id=$1 AND s.import_sha256=$2 AND f.applied_seq=$3
                 AND CURRENT_SETTING('synchronous_commit')='on'
                 AND NOT EXISTS (SELECT 1 FROM public.publication_guards
                                 WHERE store_id=$1 AND relation='review_source_quarantine')
                 AND NOT EXISTS (SELECT 1 FROM scoped WHERE (
                     JSONB_TYPEOF(facts->'generation')='number' AND generation>0
                     AND JSONB_TYPEOF(facts->'run_id')='string'
                     AND identity='["' || run_id || '",' || generation::text || ']'
                 ) IS NOT TRUE)"#,
        )
        .bind(&store.id)
        .bind(&store.digest)
        .bind(frontier)
        .bind(run.map(|id| id.to_string()))
        .bind(through)
        .fetch_all(&store.pg))
        .await
        .context("read_postgresql_file_catalog")?;
        native::require_confirmed(store)?;
        ensure!(
            store.execution_confirmed() == frontier,
            "file_catalog_frontier_changed"
        );
        rows
    };
    ensure!(!rows.is_empty(), "file_catalog_owner_unavailable");
    let mut bundles = Vec::new();
    for selected in rows {
        let Some(body) = selected.body else { continue };
        let facts: Value = serde_json::from_str(&body)?;
        let id: RunId = facts["run_id"]
            .as_str()
            .context("file_catalog_run_missing")?
            .parse()?;
        ensure!(
            selected.valid_run
                && run.is_none_or(|expected| id == expected)
                && facts.get("published_at").is_some(),
            "file_catalog_binding_invalid"
        );
        let row: AcceptedCatalog = serde_json::from_value(facts)?;
        let manifest: Value = serde_json::from_str(&row.manifest_json)?;
        ensure!(
            std::path::Path::new(&row.export_root).is_absolute()
                && row.manifest_sha256 == sha256_hex(row.manifest_json.as_bytes())
                && manifest["schema_version"] == 1
                && manifest["run_id"] == id.to_string()
                && manifest["base_generation"]
                    == selected.base.context("file_catalog_generation_missing")?
                && manifest["settling_stage_execution_id"]
                    == selected.stage.context("file_catalog_stage_missing")?
                && manifest["settling_agent_execution_id"]
                    == selected.agent.context("file_catalog_agent_missing")?,
            "file_catalog_manifest_mismatch"
        );
        bundles.push((id, row));
    }
    Ok(bundles)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::writer;
    use serde_json::json;
    use sqlx::PgPool;
    use std::{sync::Arc, time::Duration};

    struct Fixture {
        _root: tempfile::TempDir,
        url: String,
        db: PgPool,
        pg: PgPool,
        store: String,
        run: RunId,
        first: AcceptedCatalog,
        latest: AcceptedCatalog,
    }

    async fn local(url: &str) -> Result<PgPool> {
        let db = crate::pg_fixture::registered(url).await?;
        Ok(db)
    }

    impl Fixture {
        async fn new() -> Result<Self> {
            let pg = crate::pg_fixture::server().await?;
            crate::review_storage::verify_backend(&pg).await?;
            let root = tempfile::tempdir()?;
            let url = format!(
                "{}",
                root.path().join("control.sqlite").display()
            );
            let db = local(&url).await?;
            let run = RunId::new();
            let idea = domain::ids::IdeaId::new().to_string();
            let stage = domain::ids::StageExecutionId::new().to_string();
            let export = root.path().to_str().context("test export path")?;
            sqlx::query(
                "INSERT INTO ideas(id,title,body,created_at)
                         VALUES($1,'bundle','source','2026-12-14T01:00:00Z')",
            )
            .bind(&idea)
            .execute(&db)
            .await?;
            sqlx::query("INSERT INTO runs(id,idea_id,status,workflow_id,workflow_title,workspace_root,artifact_root,started_at,current_state)
                         VALUES($1,$2,'running','wf','wf',$3,$4,'2026-12-14T01:00:00Z','review')")
                .bind(run.to_string()).bind(idea).bind(export).bind(export).execute(&db).await?;
            sqlx::query(
                "INSERT INTO stage_executions(id,run_id,stage_id,label,status,started_at)
                         VALUES($1,$2,'review','review','running','2026-12-14T01:01:00Z')",
            )
            .bind(&stage)
            .bind(run.to_string())
            .execute(&db)
            .await?;
            for (generation, base, published) in
                [(1_i64, 0_i64, Some("2026-12-14T01:03:00Z")), (10, 1, None)]
            {
                let agent = domain::ids::AgentExecutionId::new().to_string();
                sqlx::query("INSERT INTO agent_executions(id,stage_execution_id,owner_id,agent_id,provider,status,started_at)
                             VALUES($1,$2,$3,'producer','test','completed','2026-12-14T01:02:00Z')")
                    .bind(&agent).bind(&stage).bind(&stage).execute(&db).await?;
                let manifest = serde_json::to_string_pretty(&json!({
                    "schema_version":1, "run_id":run, "base_generation":base,
                    "source_stage_execution_id":stage,"source_agent_execution_id":agent,
                    "settling_stage_execution_id":stage,"settling_agent_execution_id":agent,
                    "hashes":{"proposal":sha256_hex(b"proposal")},"sizes":{"proposal":8}
                }))?;
                let digest = sha256_hex(manifest.as_bytes());
                sqlx::query("INSERT INTO workflow_output_generations
                             (run_id,generation,stage_execution_id,agent_execution_id,base_generation,inputs_json,idempotency_key,request_hash,created_at)
                             VALUES($1,$2,$3,$4,$5,'[]',$6,$7,'2026-12-14T01:02:30Z')")
                    .bind(run.to_string()).bind(generation).bind(&stage).bind(&agent).bind(base)
                    .bind(&agent).bind(&digest).execute(&db).await?;
                sqlx::query("INSERT INTO p114_native_file_bundles
                             (run_id,generation,export_root,manifest_sha256,manifest_json,published_at)
                             VALUES($1,$2,$3,$4,$5,$6)")
                    .bind(run.to_string()).bind(generation).bind(export).bind(digest)
                    .bind(manifest).bind(published).execute(&db).await?;
            }
            let first = accepted_at(&db, run, 1)
                .await?
                .context("historical first")?;
            let latest = accepted_at(&db, run, i64::MAX)
                .await?
                .context("historical latest")?;
            assert_eq!(first.generation, 1);
            assert_eq!(first.published_at.as_deref(), Some("2026-12-14T01:03:00Z"));
            assert_eq!(latest.generation, 10);
            assert!(latest.published_at.is_none());
            assert_eq!(accepted_runs(&db).await?, [run]);
            crate::pg_fixture::require_owner(&db, pg.clone()).await?;
            let store = session_store::get(&db).context("bound owner")?.id.clone();
            Ok(Self {
                _root: root,
                url,
                db,
                pg,
                store,
                run,
                first,
                latest,
            })
        }

        async fn stop(&self) {
            if let Some(writer) = writer::shared_writer_for(&self.db).await {
                writer.shutdown().await;
            }
            self.db.close().await;
        }

        async fn finish(self) -> Result<()> {
            self.stop().await;
            sqlx::query("DELETE FROM public.run_progress WHERE store_id=$1")
                .bind(&self.store)
                .execute(&self.pg)
                .await?;
            sqlx::query("DELETE FROM public.session_stores WHERE store_id=$1")
                .bind(&self.store)
                .execute(&self.pg)
                .await?;
            self.pg.close().await;
            Ok(())
        }

        async fn unavailable(&self) {
            assert!(accepted_at(&self.db, self.run, i64::MAX).await.is_err());
            assert!(accepted_at(&self.db, RunId::new(), 0).await.is_err());
            assert!(accepted_runs(&self.db).await.is_err());
        }
    }

    #[tokio::test]
    #[ignore = "isolated PostgreSQL"]
    async fn admission_timeout_before_catalog_read_is_transient() -> Result<()> {
        let f = Fixture::new().await?;
        let writer = native::writer(&f.db).await?.unwrap();
        let err = accepted_at(&f.db, f.run, i64::MAX).await.unwrap_err();
        assert_eq!(err.to_string(), "file_catalog_read_timeout");
        assert!(err.downcast_ref::<crate::review_storage::StorageError>()
            .is_some_and(|s| s.retryable()));
        drop(writer);
        assert!(accepted_at(&f.db, f.run, i64::MAX).await?.is_some());
        f.finish().await
    }

    #[tokio::test]
    #[ignore = "isolated PostgreSQL"]
    async fn confirmed_catalog_preserves_exact_values_and_absence_without_local_connections(
    ) -> Result<()> {
        let f = Fixture::new().await?;
        let mut readers = Vec::new();
        for _ in 1..f.db.options().get_max_connections() {
            readers.push(f.db.acquire().await?);
        }
        let lock = f.db.begin().await?;
        tokio::time::timeout(Duration::from_secs(3), async {
            assert_eq!(accepted_runs(&f.db).await?, [f.run]);
            assert!(accepted_at(&f.db, RunId::new(), i64::MAX).await?.is_none());
            assert!(accepted_at(&f.db, f.run, 0).await?.is_none());
            for (through, expected) in [
                (1, &f.first),
                (9, &f.first),
                (10, &f.latest),
                (i64::MAX, &f.latest),
            ] {
                assert_eq!(
                    accepted_at(&f.db, f.run, through).await?.as_ref(),
                    Some(expected)
                );
            }
            Ok::<_, anyhow::Error>(())
        })
        .await??;
        lock.rollback().await?;
        drop(readers);
        f.finish().await
    }

    #[tokio::test]
    #[ignore = "isolated PostgreSQL"]
    async fn published_at_follows_writer_commit_rollback_outage_and_restart() -> Result<()> {
        let mut f = Fixture::new().await?;
        let at = chrono::Utc::now();
        for commit in [false, true] {
            let mut tx =
                writer::begin_repository_transaction(&f.db, "workflow_outputs.file_publish")
                    .await?;
            let changed = sqlx::query(
                "UPDATE p114_native_file_bundles SET published_at=$1
                 WHERE run_id=$2 AND generation=$3 AND manifest_sha256=$4 AND published_at IS NULL",
            )
            .bind(at.to_rfc3339())
            .bind(f.run.to_string())
            .bind(f.latest.generation)
            .bind(&f.latest.manifest_sha256)
            .execute(&mut **tx)
            .await?;
            assert_eq!(changed.rows_affected(), 1);
            if commit {
                tx.commit().await?;
                f.latest.published_at = Some(at.to_rfc3339());
            } else {
                tx.rollback().await?;
            }
            assert_eq!(
                accepted_at(&f.db, f.run, i64::MAX).await?.as_ref(),
                Some(&f.latest)
            );
        }
        crate::session_store::get(&f.db).unwrap().pg.close().await;
        f.unavailable().await;
        f.stop().await;
            f.unavailable().await;
        f.db = local(&f.url).await?;
    f.pg = crate::pg_fixture::server().await?;
        crate::pg_fixture::require_owner(&f.db, f.pg.clone()).await?;
        assert_eq!(
            accepted_at(&f.db, f.run, i64::MAX).await?.as_ref(),
            Some(&f.latest)
        );
        f.finish().await
    }

    #[tokio::test]
    #[ignore = "isolated PostgreSQL"]
    async fn moved_or_damaged_catalog_never_falls_back_to_an_older_bundle_or_bypasses_quarantine(
    ) -> Result<()> {
        let f = Fixture::new().await?;
        let identity = json!([f.run, f.latest.generation]).to_string();
        let original: String = sqlx::query_scalar(
            "SELECT facts::text FROM public.publication_guards
            WHERE store_id=$1 AND relation='control_p114_native_file_bundles' AND identity=$2",
        )
        .bind(&f.store)
        .bind(&identity)
        .fetch_one(&f.pg)
        .await?;
        for (key, value) in [
            ("published_at", None),
            ("run_id", Some(json!(RunId::new()))),
            ("generation", Some(json!(11))),
            ("generation", Some(json!("10"))),
            ("manifest_sha256", Some(json!("a".repeat(64)))),
            ("manifest_json", Some(json!({}))),
        ] {
            let mut facts: Value = serde_json::from_str(&original)?;
            let map = facts.as_object_mut().context("catalog fixture")?;
            assert!(map.remove(key).is_some());
            if let Some(value) = value {
                map.insert(key.into(), value);
            }
            let changed = sqlx::query(
                "UPDATE public.publication_guards SET facts=$3::text::jsonb
                WHERE store_id=$1 AND relation='control_p114_native_file_bundles' AND identity=$2",
            )
            .bind(&f.store)
            .bind(&identity)
            .bind(facts.to_string())
            .execute(&f.pg)
            .await?;
            assert_eq!(changed.rows_affected(), 1);
            assert!(accepted_at(&f.db, f.run, 10).await.is_err(), "{key}");
            assert!(accepted_runs(&f.db).await.is_err(), "{key}");
        }
        sqlx::query(
            "UPDATE public.publication_guards SET facts=$3::text::jsonb
            WHERE store_id=$1 AND relation='control_p114_native_file_bundles' AND identity=$2",
        )
        .bind(&f.store)
        .bind(&identity)
        .bind(original)
        .execute(&f.pg)
        .await?;
        assert_eq!(
            accepted_at(&f.db, f.run, 10).await?.as_ref(),
            Some(&f.latest)
        );
        sqlx::query(
            "INSERT INTO public.publication_guards(store_id,relation,identity,facts)
            VALUES($1,'review_source_quarantine','test','{}'::jsonb)",
        )
        .bind(&f.store)
        .execute(&f.pg)
        .await?;
        f.unavailable().await;
        f.finish().await
    }
}
