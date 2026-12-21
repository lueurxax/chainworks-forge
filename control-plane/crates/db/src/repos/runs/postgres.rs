//! Canonical run reads share a PostgreSQL statement snapshot with the policy guard.
//! Callers inside an open control transaction read their own writes via find_by_id_tx.
use super::{IdeaId, Run, RunId, SELECT_COLS};
use crate::{
    evidence_spool::sha256_hex,
    review_storage::{bounded, REMOTE_DEADLINE},
    session_store::{self, authority::native, Store},
};
use anyhow::{ensure, Context, Result};
use serde_json::Value;
use sqlx::{AssertSqlSafe, Row};

pub(super) use crate::repos::command_journal::postgres::owner;

const SNAPSHOTS: [&str; 2] = ["workflow_snapshot_json", "catalog_snapshot_json"];

#[derive(serde::Deserialize)]
struct ContextSnapshot {
    workflow: Option<ContextWorkflow>,
}

#[derive(serde::Deserialize)]
struct ContextWorkflow {
    review_context_contract_version: Option<String>,
}

fn decode(identity: &str, live: &str, frozen: &str, context_version: Option<&str>) -> Result<Run> {
    let mut row: Value = serde_json::from_str(live)?;
    let mut plans: Value = serde_json::from_str(frozen)?;
    ensure!(
        row["id"].as_str() == Some(identity) && plans["id"].as_str() == Some(identity),
        "run_identity_mismatch"
    );
    for hash in ["workflow_snapshot_hash", "catalog_snapshot_hash"] {
        ensure!(
            row.get(hash) == plans.get(hash),
            "run_snapshot_binding_mismatch"
        );
    }
    for column in SNAPSHOTS {
        ensure!(row.get(column).is_none(), "run_snapshot_duplicate");
        row[column] = plans
            .get_mut(column)
            .context("run_snapshot_missing")?
            .take();
    }
    ensure!(
        SELECT_COLS.split(',').all(|c| row.get(c.trim()).is_some()),
        "run_control_incomplete"
    );
    let run: Run = serde_json::from_value(row).context("invalid_run_record")?;
    for (hash, body) in [
        (&run.workflow_snapshot_hash, &run.workflow_snapshot_json),
        (&run.catalog_snapshot_hash, &run.catalog_snapshot_json),
    ] {
        if let Some(expected) = hash {
            let text = body.as_ref().context("run_snapshot_missing")?;
            ensure!(
                sha256_hex(text.as_bytes()) == *expected,
                "run_snapshot_digest_mismatch"
            );
        }
    }
    let version = run
        .workflow_snapshot_json
        .as_deref()
        .map(serde_json::from_str::<ContextSnapshot>)
        .transpose()
        .context("run_context_invalid")?
        .and_then(|snapshot| snapshot.workflow)
        .and_then(|workflow| workflow.review_context_contract_version);
    ensure!(
        version.as_deref() == context_version,
        "run_context_mismatch"
    );
    Ok(run)
}

enum Selection {
    Run(RunId),
    Transport(RunId),
    Idea(IdeaId),
    Active,
    Completed(i64),
}

/// The outer join distinguishes a genuinely empty result from a failed store check.
/// Both control rows are required even when neither plan has been frozen.
async fn select<T>(
    store: &Store,
    selection: Selection,
    project: impl Fn(Run, &sqlx::postgres::PgRow) -> Result<T>,
) -> Result<Vec<T>> {
    let (keys, parameter) = match selection {
        Selection::Run(id) | Selection::Transport(id) => (
            "relation IN ('runs','control_runs','control_run_snapshots') AND identity=$4",
            Some(id.to_string()),
        ),
        Selection::Idea(id) => (
            "relation IN ('runs','control_runs') AND facts->>'idea_id'=$4",
            Some(id.to_string()),
        ),
        Selection::Active => (
            "relation IN ('runs','control_runs') AND facts->>'status' NOT IN ('completed','failed','cancelled')",
            None,
        ),
        Selection::Completed(_) => (
            "relation IN ('runs','control_runs') AND facts->>'status'='completed'",
            None,
        ),
    };
    let order = match selection {
        Selection::Completed(_) => r#"(r.facts->>'completed_at') COLLATE "C" DESC NULLS LAST,"#,
        _ => "",
    };
    let limit = match selection {
        Selection::Completed(_) => "LIMIT $4",
        _ => "",
    };
    let (columns, head) = match selection {
        Selection::Transport(_) => (
            "h.generation, h.base_generation,",
            "LEFT JOIN LATERAL (
                 SELECT generation, base_generation FROM public.workflow_output_generations
                 WHERE store_id=s.store_id AND run_id=keys.identity
                 ORDER BY generation DESC LIMIT 1
             ) h ON TRUE",
        ),
        _ => ("", ""),
    };
    let sql = format!(
        r#"SELECT keys.identity, {columns} r.facts::text AS live, p.facts::text AS frozen,
           g.facts->>'context_version' AS context_version,
           (g.facts->>'id'=keys.identity
             AND g.facts->'context_valid'='1'::jsonb AND g.facts ? 'context_version'
             AND g.facts->'idea_id'=r.facts->'idea_id'
             AND g.facts->'status'=r.facts->'status'
             AND g.facts->'current_state'=r.facts->'current_state'
             AND g.facts->'cancellation_requested_at'=r.facts->'cancellation_requested_at'
             AND g.facts->'workflow_snapshot_hash'=r.facts->'workflow_snapshot_hash'
             AND g.facts->'catalog_snapshot_hash'=r.facts->'catalog_snapshot_hash') IS TRUE AS matches
         FROM public.session_stores s JOIN public.execution_frontiers f USING(store_id)
         LEFT JOIN (SELECT DISTINCT identity FROM public.publication_guards
                    WHERE store_id=$1 AND {keys}) keys ON TRUE
         LEFT JOIN public.publication_guards r
           ON r.store_id=s.store_id AND r.relation='control_runs' AND r.identity=keys.identity
         LEFT JOIN public.publication_guards p
           ON p.store_id=s.store_id AND p.relation='control_run_snapshots' AND p.identity=keys.identity
         LEFT JOIN public.publication_guards g
           ON g.store_id=s.store_id AND g.relation='runs' AND g.identity=keys.identity
         {head}
         WHERE s.store_id=$1 AND s.import_sha256=$2 AND f.applied_seq >= $3
           AND current_setting('synchronous_commit')='on'
           AND NOT EXISTS (SELECT 1 FROM public.publication_guards q
                           WHERE q.store_id=$1 AND q.relation='review_source_quarantine')
         ORDER BY {order} (r.facts->>'started_at') COLLATE "C" DESC NULLS LAST,
                  keys.identity COLLATE "C" {limit}"#
    );
    let rows = {
        let _admission =
            tokio::time::timeout(REMOTE_DEADLINE, store.publication_read())
                .await
                .context("run_read_timeout")?;
        native::require_known(store)?;
        let mut query = sqlx::query(AssertSqlSafe(sql.as_str()))
            .bind(&store.id)
            .bind(&store.digest)
            .bind(store.execution_confirmed());
        if let Some(key) = parameter {
            query = query.bind(key);
        } else if let Selection::Completed(count) = selection {
            query = query.bind(count);
        }
        bounded(query.fetch_all(&store.pg))
            .await
            .context("read_postgresql_runs")?
    };
    ensure!(!rows.is_empty(), "run_owner_unavailable");
    let mut result = Vec::with_capacity(rows.len());
    for row in rows {
        if let Some(identity) = row.try_get::<Option<String>, _>("identity")? {
            ensure!(row.try_get::<bool, _>("matches")?, "run_guard_mismatch");
            let live: Option<&str> = row.try_get("live")?;
            let frozen: Option<&str> = row.try_get("frozen")?;
            let run = decode(
                &identity,
                live.context("run_control_missing")?,
                frozen.context("run_snapshot_missing")?,
                row.try_get("context_version")?,
            )?;
            result.push(project(run, &row)?);
        }
    }
    Ok(result)
}

async fn read(store: &Store, selection: Selection) -> Result<Vec<Run>> {
    select(store, selection, |run, _| Ok(run)).await
}

pub(crate) async fn transport_snapshot(
    store: &Store,
    id: RunId,
) -> Result<super::TransportSnapshot> {
    let mut rows = select(store, Selection::Transport(id), |run, row| {
        Ok(super::TransportSnapshot {
            workflow_snapshot_json: run.workflow_snapshot_json,
            generation: row.try_get("generation")?,
            base_generation: row.try_get("base_generation")?,
        })
    })
    .await?;
    ensure!(rows.len() <= 1, "duplicate_run_identity");
    rows.pop().context("rollout readback run not found")
}

pub(crate) async fn find_by_id(owner: &Store, id: RunId) -> Result<Option<Run>> {
    let mut rows = read(owner, Selection::Run(id)).await?;
    ensure!(rows.len() <= 1, "duplicate_run_identity");
    let run = rows.pop();
    if let Some(value) = &run {
        session_store::progress::observe_run(owner, value.id);
    }
    Ok(run)
}

pub(crate) async fn list_by_idea(owner: &Store, id: IdeaId) -> Result<Vec<Run>> {
    read(owner, Selection::Idea(id)).await
}

pub(crate) async fn list_active(owner: &Store) -> Result<Vec<Run>> {
    read(owner, Selection::Active).await
}

pub(crate) async fn list_completed(
    owner: &Store,
    limit: i64,
) -> Result<Vec<Run>> {
    read(owner, Selection::Completed(limit)).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use sqlx::PgPool;
    use crate::{repos::runs, writer};
    use domain::run::RunStatus;
    use std::{sync::Arc, time::Duration};

    const WORKFLOW: &str = r#"{ "workflow": { "review_context_contract_version": "v1", "execution": { "artifact_transport": "versioned_api" } } }"#;
    const CATALOG: &str = "{\n  \"agents\": { \"alpha\": {} }\n}\n";

    struct Fixture {
        _root: tempfile::TempDir,
        url: String,
        db: PgPool,
        pg: PgPool,
        id: String,
        run: Run,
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
            let idea = IdeaId::new();
            let id = RunId::new();
            sqlx::query(
                "INSERT INTO ideas(id,title,body,created_at)
                         VALUES($1,'title','body','2026-12-14T01:00:00Z')",
            )
            .bind(idea.to_string())
            .execute(&db)
            .await?;
            sqlx::query(r#"INSERT INTO runs(id,idea_id,status,workflow_id,workflow_title,
                          workspace_root,artifact_root,started_at,current_state,workflow_snapshot_json,
                          catalog_snapshot_json,workflow_snapshot_hash,catalog_snapshot_hash,
                          review_routing_json,delivery_configuration_json,closeout_readiness_mode)
                          VALUES($1,$2,'running','wf','wf','root','artifacts','2026-12-14T01:00:00Z',
                                 'review',$3,$4,$5,$6,'{ "reviewers": [] }','{ }','enforcement')"#)
                .bind(id.to_string())
                .bind(idea.to_string())
                .bind(WORKFLOW)
                .bind(CATALOG)
                .bind(sha256_hex(WORKFLOW.as_bytes()))
                .bind(sha256_hex(CATALOG.as_bytes()))
                .execute(&db)
                .await?;
            let run = runs::find_by_id(&db, id).await?.context("seed run")?;
            crate::pg_fixture::require_owner(&db, pg.clone()).await?;
            let id = session_store::get(&db).context("bound owner")?.id.clone();
            Ok(Self {
                _root: root,
                url,
                db,
                pg,
                id,
                run,
            })
        }

        async fn snapshot_revision(&self) -> Result<String> {
            Ok(sqlx::query_scalar(
                "SELECT xmin::text FROM public.publication_guards
                 WHERE store_id=$1 AND relation='control_run_snapshots' AND identity=$2",
            )
            .bind(&self.id)
            .bind(self.run.id.to_string())
            .fetch_one(&self.pg)
            .await?)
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
                .bind(&self.id)
                .execute(&self.pg)
                .await?;
            sqlx::query("DELETE FROM public.session_stores WHERE store_id=$1")
                .bind(&self.id)
                .execute(&self.pg)
                .await?;
            self.pg.close().await;
            Ok(())
        }
    }

    #[tokio::test]
    #[ignore = "isolated PostgreSQL"]
    async fn canonical_run_and_lists_without_local_connections() -> Result<()> {
        let mut f = Fixture::new().await?;
        let initial = f.snapshot_revision().await?;
        let mut finished = f.run.clone();
        finished.id = RunId::new();
        finished.status = RunStatus::Completed;
        finished.started_at = "2026-12-13T00:00:00Z".parse()?;
        finished.completed_at = Some("2026-12-13T01:00:00Z".parse()?);
        finished.workflow_snapshot_json = None;
        finished.workflow_snapshot_hash = None;
        finished.catalog_snapshot_json = None;
        finished.catalog_snapshot_hash = None;
        runs::insert(&f.db, &finished).await?;
        let mut tx =
            writer::begin_repository_transaction(&f.db, "runs.update_current_state").await?;
        sqlx::raw_sql(
            "SAVEPOINT tentative;
            UPDATE runs SET workflow_snapshot_json=NULL,workflow_snapshot_hash=NULL;
            ROLLBACK TO tentative; RELEASE tentative;",
        )
        .execute(&mut **tx)
        .await?;
        runs::update_current_state_tx(&mut tx, f.run.id, "approval").await?;
        f.run.current_state = Some("approval".into());
        let expected = serde_json::to_value(&f.run)?;
        assert_eq!(
            serde_json::to_value(runs::find_by_id_tx(&mut tx, f.run.id).await?)?,
            expected
        );
        tx.commit().await?;
        assert_eq!(initial, f.snapshot_revision().await?);

        // Occupy the last command connection with a transaction.
        let mut readers = Vec::new();
        for _ in 1..f.db.options().get_max_connections() {
            readers.push(f.db.acquire().await?);
        }
        let lock = f.db.begin().await?;
        tokio::time::timeout(Duration::from_secs(3), async {
            let active = runs::find_by_id(&f.db, f.run.id)
                .await?
                .context("active run")?;
            assert!(active.uses_versioned_outputs());
            assert_eq!(serde_json::to_value(active)?, expected);
            assert!(runs::find_by_id(&f.db, RunId::new()).await?.is_none());
            assert_eq!(
                serde_json::to_value(runs::list_active(&f.db).await?)?,
                serde_json::json!([expected])
            );
            assert_eq!(
                serde_json::to_value(runs::list_completed(&f.db, 0).await?)?,
                serde_json::json!([finished])
            );
            assert_eq!(
                serde_json::to_value(runs::list_by_idea(&f.db, f.run.idea_id).await?)?,
                serde_json::json!([expected, finished])
            );
            Ok::<_, anyhow::Error>(())
        })
        .await??;
        lock.rollback().await?;
        drop(readers);

        let catalog = r#"{ "agents": { "beta": {} } }"#;
        let mut tx =
            writer::begin_repository_transaction(&f.db, "runs.update_current_state").await?;
        sqlx::query(
            "UPDATE runs SET catalog_snapshot_json=$1,catalog_snapshot_hash=$2 WHERE id=$3",
        )
        .bind(catalog)
        .bind(sha256_hex(catalog.as_bytes()))
        .bind(f.run.id.to_string())
        .execute(&mut **tx)
        .await?;
        tx.commit().await?;
        assert_ne!(initial, f.snapshot_revision().await?);
        f.run.catalog_snapshot_json = Some(catalog.into());
        f.run.catalog_snapshot_hash = Some(sha256_hex(catalog.as_bytes()));
        f.stop().await;
        assert!(runs::find_by_id(&f.db, f.run.id).await.is_err());
        f.db = local(&f.url).await?;
        crate::pg_fixture::require_owner(&f.db, f.pg.clone()).await?;
        assert_eq!(
            serde_json::to_value(runs::find_by_id(&f.db, f.run.id).await?)?,
            serde_json::to_value(&f.run)?
        );
        f.finish().await
    }

    #[tokio::test]
    #[ignore = "isolated PostgreSQL"]
    async fn run_guard_corruption_and_postgres_loss_are_not_local_hits() -> Result<()> {
        let mut f = Fixture::new().await?;
        for (relation, field, bad, good) in [
            ("runs", "context_version", "other", "v1"),
            (
                "control_run_snapshots",
                "workflow_snapshot_json",
                "{}",
                WORKFLOW,
            ),
        ] {
            for value in [bad, good] {
                let change = sqlx::query(
                    "UPDATE public.publication_guards
                    SET facts=jsonb_set(facts,ARRAY[$4::text],to_jsonb($5::text))
                    WHERE store_id=$1 AND identity=$2 AND relation=$3",
                )
                .bind(&f.id)
                .bind(f.run.id.to_string())
                .bind(relation)
                .bind(field)
                .bind(value)
                .execute(&f.pg)
                .await?;
                assert_eq!(change.rows_affected(), 1);
                if value == bad {
                    assert!(runs::find_by_id(&f.db, f.run.id).await.is_err());
                    assert!(runs::transport_snapshot(&f.db, f.run.id).await.is_err());
                    assert!(runs::list_active(&f.db).await.is_err());
                } else {
                    assert!(runs::find_by_id(&f.db, f.run.id).await?.is_some());
                }
            }
        }
        // This run was created after recovery and has never published.
        // On owner loss a verified advance can retry, an unknown ID cannot.
        let mut next = f.run.clone();
        next.id = RunId::new();
        next.status = RunStatus::Completed;
        next.completed_at = Some("2026-12-14T02:00:00Z".parse()?);
        runs::insert(&f.db, &next).await?;
        assert!(runs::find_by_id(&f.db, next.id).await?.is_some());
        crate::session_store::get(&f.db).unwrap().pg.close().await;
        let error = crate::repos::projections::publish_run_progress(&f.db, next.id)
            .await.unwrap_err();
        assert!(error.is::<session_store::ProgressPublicationPending>());
        let missing = crate::repos::projections::publish_run_progress(&f.db, RunId::new())
            .await.unwrap_err();
        assert!(!missing.is::<session_store::ProgressPublicationPending>());
        assert!(runs::find_by_id(&f.db, f.run.id).await.is_err());
        assert!(runs::transport_snapshot(&f.db, f.run.id).await.is_err());
        assert!(runs::list_by_idea(&f.db, f.run.idea_id).await.is_err());
        assert!(runs::list_completed(&f.db, 10).await.is_err());
        f.pg = crate::pg_fixture::server().await?;
        f.finish().await
    }
}
