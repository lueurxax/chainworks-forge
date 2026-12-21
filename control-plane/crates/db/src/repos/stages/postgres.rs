//! Read committed stages and their publication guards in one PostgreSQL snapshot.
//! Callers with an open control transaction use the *_tx methods for their own writes.
use super::{RunId, StageExecution, StageExecutionId, SELECT_COLS};
use crate::{
    review_storage::{bounded, REMOTE_DEADLINE},
    session_store::{authority::native, Store},
};
use anyhow::{ensure, Context, Result};
use serde_json::Value;
use sqlx::{AssertSqlSafe, Row};
use std::collections::HashSet;

pub(super) use crate::repos::command_journal::postgres::owner;

enum Selection<'a> {
    Stage(StageExecutionId),
    Run(RunId),
    Transition(RunId, &'a str),
}

fn decode(identity: &str, body: &str, guard: &str) -> Result<(StageExecution, i64)> {
    let facts: Value = serde_json::from_str(body)?;
    let guard: Value = serde_json::from_str(guard)?;
    // Serde accepts absent Option fields and externally tagged unit variants.
    // The control record instead contains every column, with explicit JSON nulls.
    ensure!(
        SELECT_COLS
            .split(',')
            .all(|c| facts.get(c.trim()).is_some())
            && facts["status"].is_string()
            && (facts["settlement_kind"].is_string() || facts["settlement_kind"].is_null()),
        "stage_control_invalid"
    );
    for key in [
        "id",
        "run_id",
        "stage_id",
        "stage_type",
        "iteration",
        "attempt_number",
        "status",
        "completed_at",
    ] {
        ensure!(facts.get(key) == guard.get(key), "stage_guard_mismatch");
    }
    let order = guard["rowid"].as_i64().context("stage_order_invalid")?;
    let stage: StageExecution =
        serde_json::from_value(facts).map_err(|_| anyhow::anyhow!("stage_control_invalid"))?;
    ensure!(
        guard["id"].as_str() == Some(identity)
            && stage.id.to_string() == identity
            && guard["run_id"] == stage.run_id.to_string(),
        "stage_identity_mismatch"
    );
    Ok((stage, order))
}

async fn read(
    store: &Store,
    selection: Selection<'_>,
) -> Result<Vec<StageExecution>> {
    let (predicate, value) = match selection {
        Selection::Stage(id) => ("identity=$4", id.to_string()),
        Selection::Run(id) => ("facts->>'run_id'=$4", id.to_string()),
        Selection::Transition(id, _) => (
            "facts->>'run_id'=$4 AND facts->>'stage_id'=$5",
            id.to_string(),
        ),
    };
    let order = match selection {
        Selection::Transition(_, _) => {
            r#"c.facts->'iteration' DESC, c.facts->'attempt_number' DESC,
            (c.facts->>'started_at') COLLATE "C" DESC, g.facts->'rowid' DESC"#
        }
        _ => r#"(c.facts->>'started_at') COLLATE "C" ASC, k.identity COLLATE "C" ASC"#,
    };
    // A moved or missing row on either side must not disappear from the list.
    // A healthy store with no keys returns one NULL identity. A failed store
    // check returns no rows, even when the requested stage does not exist.
    let sql = format!(
        r#"SELECT k.identity, c.facts::text AS body, g.facts::text AS guard,
                  (r.facts->'id'=c.facts->'run_id'
                   AND r.facts->'context_valid'='1'::jsonb
                   AND r.facts->'context_version' IN ('null'::jsonb,'"v1"'::jsonb)) IS TRUE AS valid_run
           FROM public.session_stores s JOIN public.execution_frontiers f USING(store_id)
           LEFT JOIN (SELECT DISTINCT identity FROM public.publication_guards
                      WHERE store_id=$1 AND relation IN ('stage_executions','control_stage_executions')
                        AND {predicate}) k ON TRUE
           LEFT JOIN public.publication_guards c
             ON c.store_id=s.store_id AND c.relation='control_stage_executions' AND c.identity=k.identity
           LEFT JOIN public.publication_guards g
             ON g.store_id=s.store_id AND g.relation='stage_executions' AND g.identity=k.identity
           LEFT JOIN public.publication_guards r
             ON r.store_id=s.store_id AND r.relation='runs' AND r.identity=c.facts->>'run_id'
           WHERE s.store_id=$1 AND s.import_sha256=$2 AND f.applied_seq=$3
             AND current_setting('synchronous_commit')='on'
             AND NOT EXISTS (SELECT 1 FROM public.publication_guards q
                             WHERE q.store_id=$1 AND q.relation='review_source_quarantine')
           ORDER BY {order}"#
    );
    let rows = {
        let _admission =
            tokio::time::timeout(REMOTE_DEADLINE, store.publication_read())
                .await
                .context("stage_read_timeout")?;
        native::require_confirmed(store)?;
        let frontier = store.execution_confirmed();
        let mut query = sqlx::query(AssertSqlSafe(sql.as_str()))
            .bind(&store.id)
            .bind(&store.digest)
            .bind(frontier)
            .bind(value);
        if let Selection::Transition(_, state) = selection {
            query = query.bind(state);
        }
        let rows = bounded(query.fetch_all(&store.pg))
            .await
            .context("read_postgresql_stages")?;
        native::require_confirmed(store)?;
        ensure!(
            store.execution_confirmed() == frontier,
            "stage_frontier_changed"
        );
        rows
    };
    ensure!(!rows.is_empty(), "stage_owner_unavailable");
    let mut result = Vec::with_capacity(rows.len());
    let mut orders = HashSet::with_capacity(rows.len());
    for row in rows {
        if let Some(identity) = row.try_get::<Option<&str>, _>("identity")? {
            ensure!(row.try_get::<bool, _>("valid_run")?, "stage_run_invalid");
            let body: Option<&str> = row.try_get("body")?;
            let guard: Option<&str> = row.try_get("guard")?;
            let (stage, order) = decode(
                identity,
                body.context("stage_control_missing")?,
                guard.context("stage_guard_missing")?,
            )?;
            let matches = match selection {
                Selection::Stage(id) => stage.id == id,
                Selection::Run(id) => stage.run_id == id,
                Selection::Transition(id, state) => stage.run_id == id && stage.stage_id == state,
            };
            ensure!(matches, "stage_scope_mismatch");
            ensure!(orders.insert(order), "stage_order_ambiguous");
            result.push(stage);
        }
    }
    Ok(result)
}

pub(super) async fn find_by_id(
    store: &Store,
    id: StageExecutionId,
) -> Result<Option<StageExecution>> {
    let mut stages = read(store, Selection::Stage(id)).await?;
    ensure!(stages.len() <= 1, "stage_identity_ambiguous");
    Ok(stages.pop())
}

pub(crate) async fn list_by_run(
    store: &Store,
    run: RunId,
) -> Result<Vec<StageExecution>> {
    read(store, Selection::Run(run)).await
}

pub(super) async fn latest_transition_source(
    store: &Store,
    run: RunId,
    state: &str,
) -> Result<Option<StageExecution>> {
    // Validate all candidates before exposing the first. A missing guard or a
    // moved attempt must not let an older source win by falling outside LIMIT 1.
    let stages = read(store, Selection::Transition(run, state)).await?;
    Ok(stages.into_iter().next())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{repos::stages, session_store, writer};
    use domain::{ids::IdeaId, stage::StageStatus};
    use serde_json::json;
    use sqlx::{PgPool};
    use std::{sync::Arc, time::Duration};

    struct Fixture {
        root: tempfile::TempDir,
        db: PgPool,
        pg: PgPool,
        store: String,
        run: RunId,
        expected: Vec<StageExecution>,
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
            let db = local(&format!(
                "{}",
                root.path().join("control.sqlite").display()
            ))
            .await?;
            let run = RunId::new();
            let other = RunId::new();
            for id in [run, other] {
                let idea = IdeaId::new();
                sqlx::query(
                    "INSERT INTO ideas(id,title,body,created_at)
                             VALUES($1,'title','body','2026-12-14T01:00:00Z')",
                )
                .bind(idea.to_string())
                .execute(&db)
                .await?;
                sqlx::query(
                    "INSERT INTO runs(id,idea_id,status,workflow_id,workflow_title,
                     workspace_root,artifact_root,started_at,current_state,closeout_readiness_mode)
                     VALUES($1,$2,'running','wf','wf','root','artifacts',
                            '2026-12-14T01:00:00Z','review','enforcement')",
                )
                .bind(id.to_string())
                .bind(idea.to_string())
                .execute(&db)
                .await?;
            }
            // Equal timestamps with IDs in reverse order distinguish id from insertion order.
            for (id, name, key, time) in [
                (run, "review", 4, "2026-12-14T01:01:00Z"),
                (other, "review", 3, "2026-12-14T01:01:00Z"),
                (run, "approval", 2, "2026-12-14T01:01:00Z"),
                (run, "prepare", 1, "2026-12-14T01:00:00Z"),
                (run, "handoff", 18, "2026-12-14T01:02:00Z"),
                (run, "handoff", 20, "2026-12-14T01:02:00Z"),
                (run, "handoff", 19, "2026-12-14T01:02:00Z"),
                (other, "handoff", 21, "2026-12-14T01:03:00Z"),
            ] {
                sqlx::query(
                    "INSERT INTO stage_executions(id,run_id,stage_id,label,status,started_at,
                     stage_type,validation_failure_json,evidence_packet_json,recovery_snapshot_json)
                     VALUES($1,$2,$3,$3,'pending',$4,'manual_gate',$5,'{}','[]')",
                )
                .bind(uuid::Uuid::from_u128(key).to_string())
                .bind(id.to_string())
                .bind(name)
                .bind(time)
                .bind(r#"{ "errors": [] }"#)
                .execute(&db)
                .await?;
            }
            let expected = stages::list_by_run(&db, run).await?;
            assert_eq!(
                expected
                    .iter()
                    .map(|s| s.stage_id.as_str())
                    .collect::<Vec<_>>(),
                ["prepare", "approval", "review", "handoff", "handoff", "handoff"]
            );
            let latest = stages::latest_transition_source(&db, run, "handoff")
                .await?
                .context("historical source")?;
            assert_eq!(latest.id.inner(), uuid::Uuid::from_u128(19));
            crate::pg_fixture::require_owner(&db, pg.clone()).await?;
            let store = session_store::get(&db).context("bound owner")?.id.clone();
            Ok(Self {
                root,
                db,
                pg,
                store,
                run,
                expected,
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

        async fn assert_unavailable(&self) {
            assert!(stages::find_by_id(&self.db, self.expected[2].id)
                .await
                .is_err());
            assert!(stages::list_by_run(&self.db, self.run).await.is_err());
            assert!(stages::find_by_id(&self.db, StageExecutionId::new())
                .await
                .is_err());
            assert!(stages::list_by_run(&self.db, RunId::new()).await.is_err());
            assert!(
                stages::latest_transition_source(&self.db, self.run, "handoff")
                    .await
                    .is_err()
            );
        }
    }

    #[tokio::test]
    #[ignore = "isolated PostgreSQL"]
    async fn stages_keep_order_and_exact_bodies_without_local_connections() -> Result<()> {
        let f = Fixture::new().await?;
        // Occupy the last command connection with a transaction.
        let mut readers = Vec::new();
        for _ in 1..f.db.options().get_max_connections() {
            readers.push(f.db.acquire().await?);
        }
        let lock = f.db.begin().await?;
        tokio::time::timeout(Duration::from_secs(3), async {
            assert_eq!(
                serde_json::to_value(stages::list_by_run(&f.db, f.run).await?)?,
                serde_json::to_value(&f.expected)?,
            );
            for stage in &f.expected {
                assert_eq!(
                    serde_json::to_value(stages::find_by_id(&f.db, stage.id).await?)?,
                    serde_json::to_value(stage)?,
                );
            }
            assert!(stages::find_by_id(&f.db, StageExecutionId::new())
                .await?
                .is_none());
            assert!(stages::list_by_run(&f.db, RunId::new()).await?.is_empty());
            let latest = stages::latest_transition_source(&f.db, f.run, "handoff")
                .await?
                .context("native source")?;
            assert_eq!(latest.id.inner(), uuid::Uuid::from_u128(19));
            assert!(stages::latest_transition_source(&f.db, f.run, "missing")
                .await?
                .is_none());
            Ok::<_, anyhow::Error>(())
        })
        .await??;
        lock.rollback().await?;
        drop(readers);
        f.finish().await
    }

    #[tokio::test]
    #[ignore = "isolated PostgreSQL"]
    async fn stage_read_waits_for_control_commit_and_survives_rollback_and_restart() -> Result<()> {
        let mut f = Fixture::new().await?;
        let id = f.expected[2].id;
        let mut tx = writer::begin_repository_transaction(&f.db, "stages.update_status").await?;
        stages::update_status_tx(&mut tx, id, StageStatus::Ready).await?;
        assert_eq!(
            stages::find_by_id_tx(&mut tx, id)
                .await?
                .context("own write")?
                .status,
            StageStatus::Ready
        );
        {
            let read = stages::list_by_run(&f.db, f.run);
            tokio::pin!(read);
            assert!(futures_util::poll!(&mut read).is_pending());
            tx.commit().await?;
            f.expected[2].status = StageStatus::Ready;
            assert_eq!(
                serde_json::to_value(read.await?)?,
                serde_json::to_value(&f.expected)?
            );
        }
        let mut tx = writer::begin_repository_transaction(&f.db, "stages.update_status").await?;
        stages::update_status_tx(&mut tx, id, StageStatus::Running).await?;
        tx.rollback().await?;
        assert_eq!(
            stages::find_by_id(&f.db, id)
                .await?
                .context("after rollback")?
                .status,
            StageStatus::Ready
        );

        crate::session_store::get(&f.db).unwrap().pg.close().await;
        f.assert_unavailable().await;
        f.stop().await;
        f.assert_unavailable().await;
        f.db = local(&format!(
            "{}",
            f.root.path().join("control.sqlite").display()
        ))
        .await?;
        f.pg = crate::pg_fixture::server().await?;
        crate::pg_fixture::require_owner(&f.db, f.pg.clone()).await?;
        assert_eq!(
            serde_json::to_value(stages::list_by_run(&f.db, f.run).await?)?,
            serde_json::to_value(&f.expected)?
        );
        f.finish().await
    }

    #[tokio::test]
    #[ignore = "isolated PostgreSQL"]
    async fn stages_reject_invalid_records_quarantine_and_stale_frontier() -> Result<()> {
        let f = Fixture::new().await?;
        let id = f.expected[2].id;
        stages::update_status(&f.db, id, StageStatus::Ready).await?;
        for (relation, key, value) in [
            ("control_stage_executions", "retry_reason", None),
            (
                "control_stage_executions",
                "evidence_packet_json",
                Some(json!({})),
            ),
            (
                "control_stage_executions",
                "settlement_kind",
                Some(json!({"completed":null})),
            ),
            (
                "control_stage_executions",
                "run_id",
                Some(json!(RunId::new())),
            ),
            ("stage_executions", "run_id", Some(json!(RunId::new()))),
            ("stage_executions", "stage_id", Some(json!("other"))),
            ("control_stage_executions", "stage_id", Some(json!("other"))),
            ("stage_executions", "completed_at", None),
            ("stage_executions", "iteration", Some(json!("1"))),
            ("stage_executions", "rowid", Some(json!("2"))),
            ("stage_executions", "status", Some(json!("running"))),
        ] {
            let original: String = sqlx::query_scalar(
                "SELECT facts::text FROM public.publication_guards
                 WHERE store_id=$1 AND relation=$2 AND identity=$3",
            )
            .bind(&f.store)
            .bind(relation)
            .bind(id.to_string())
            .fetch_one(&f.pg)
            .await?;
            let mut mutated: Value = serde_json::from_str(&original)?;
            let map = mutated.as_object_mut().context("test record")?;
            assert!(map.remove(key).is_some());
            if let Some(v) = value {
                map.insert(key.into(), v);
            }
            for (text, valid) in [(mutated.to_string(), false), (original, true)] {
                let changed = sqlx::query(
                    "UPDATE public.publication_guards SET facts=$4::text::jsonb
                     WHERE store_id=$1 AND relation=$2 AND identity=$3",
                )
                .bind(&f.store)
                .bind(relation)
                .bind(id.to_string())
                .bind(text)
                .execute(&f.pg)
                .await?;
                assert_eq!(changed.rows_affected(), 1);
                if valid {
                    assert_eq!(
                        stages::find_by_id(&f.db, id)
                            .await?
                            .context("restored stage")?
                            .status,
                        StageStatus::Ready
                    );
                } else {
                    assert!(
                        stages::find_by_id(&f.db, id).await.is_err(),
                        "{relation}.{key}"
                    );
                    assert!(
                        stages::list_by_run(&f.db, f.run).await.is_err(),
                        "{relation}.{key}"
                    );
                    assert!(
                        stages::latest_transition_source(&f.db, f.run, "review")
                            .await
                            .is_err(),
                        "{relation}.{key}"
                    );
                }
            }
        }
        sqlx::query(
            "INSERT INTO public.publication_guards(store_id,relation,identity,facts)
             VALUES($1,'review_source_quarantine',$2,jsonb_build_object('run_id',$2::text))",
        )
        .bind(&f.store)
        .bind(f.run.to_string())
        .execute(&f.pg)
        .await?;
        f.assert_unavailable().await;
        sqlx::query(
            "DELETE FROM public.publication_guards
             WHERE store_id=$1 AND relation='review_source_quarantine'",
        )
        .bind(&f.store)
        .execute(&f.pg)
        .await?;
        assert!(stages::find_by_id(&f.db, id).await?.is_some());
        let lost = sqlx::query(
            "DELETE FROM public.publication_guards
             WHERE store_id=$1 AND relation='control_stage_executions' AND identity=$2",
        )
        .bind(&f.store)
        .bind(id.to_string())
        .execute(&f.pg)
        .await?;
        assert_eq!(lost.rows_affected(), 1);
        assert!(stages::find_by_id(&f.db, id).await.is_err());
        assert!(stages::list_by_run(&f.db, f.run).await.is_err());
        let stale = sqlx::query(
            "UPDATE public.execution_frontiers SET applied_seq=0
             WHERE store_id=$1 AND applied_seq>0",
        )
        .bind(&f.store)
        .execute(&f.pg)
        .await?;
        assert_eq!(stale.rows_affected(), 1);
        f.assert_unavailable().await;
        f.finish().await
    }
}
