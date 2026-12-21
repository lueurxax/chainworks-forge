use super::setup;
use anyhow::Result;
use db::review_storage::{self, bodies::BodyRef, candidates, Manifest, PreparedCandidate};
use domain::ids::RunId;
use sqlx::{
    postgres::PgPoolOptions,
    PgPool,
};
use std::{collections::BTreeMap, time::Duration};

async fn candidate(
    pool: &sqlx::PgPool,
    run: RunId,
    body: &str,
) -> Result<(PreparedCandidate, BTreeMap<String, String>)> {
    let name = "proposal_review_findings".to_owned();
    let manifest = Manifest {
        schema_version: 1,
        run_id: run.to_string(),
        backend: review_storage::POSTGRES_BACKEND.to_owned(),
        expected_generation: 0,
        inputs: Vec::new(),
        absences: Vec::new(),
        remote_outputs: [name.clone()].into(),
        outputs: BTreeMap::from([(
            name.clone(),
            BodyRef {
                access_scope_id: format!("workflow-output:{run}/{name}"),
                sha256: db::evidence_spool::sha256_hex(body.as_bytes()),
                size_bytes: body.len() as i64,
                mime_type: "text/plain".to_owned(),
            },
        )]),
        sources: BTreeMap::new(),
        decisions: BTreeMap::new(),
    };
    let request_hash = db::evidence_spool::sha256_hex(&serde_json::to_vec(&manifest)?);
    let route = review_storage::route(pool, run).await?;
    let candidate = candidates::reserve(
        pool,
        &route,
        manifest,
        &uuid::Uuid::new_v4().to_string(),
        &request_hash,
    )
    .await?;
    Ok((candidate, BTreeMap::from([(name, body.to_owned())])))
}

async fn private_schema() -> Result<(PgPool, PgPool, String)> {
    let admin = crate::pg_fixture::server().await?;
    let schema = format!("grouped_{}", uuid::Uuid::new_v4().simple());
    sqlx::raw_sql(sqlx::AssertSqlSafe(format!("CREATE SCHEMA {schema}")))
        .execute(&admin)
        .await?;
    let options = (*admin.connect_options()).clone().options([
        ("search_path", schema.as_str()),
        ("synchronous_commit", "off"),
    ]);
    let pg = PgPoolOptions::new()
        .max_connections(1)
        .connect_with(options)
        .await?;
    // Keep probes in the private schema. The production writer qualifies
    // every physical table with public, so shadow tables observe nothing.
    let sync: String = sqlx::query_scalar("SHOW synchronous_commit").fetch_one(&pg).await?;
    assert_eq!(sync, "off", "fixture must exercise the durability override");
    Ok((admin, pg, schema))
}

async fn drop_schema(admin: PgPool, pg: PgPool, schema: String) -> Result<()> {
    pg.close().await;
    sqlx::raw_sql(sqlx::AssertSqlSafe(format!("DROP SCHEMA {schema} CASCADE")))
        .execute(&admin)
        .await?;
    Ok(())
}

#[tokio::test]
#[ignore = "requires explicit isolated PostgreSQL fixture"]
async fn concurrent_candidates_share_durable_commits_and_isolate_rejections() -> Result<()> {
    let (admin, pg, schema) = private_schema().await?;
    let (pool, run, _) = setup().await?;
    // Observe the real top-level transaction. A rejected output must roll
    // back its candidate and its probe row to the same savepoint.
    sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
        "CREATE TABLE publications(candidate_id TEXT PRIMARY KEY, publication_xid BIGINT, publication_sync TEXT);
         CREATE FUNCTION record_publication() RETURNS trigger LANGUAGE plpgsql SET search_path=pg_catalog AS
         $$ BEGIN
            INSERT INTO {schema}.publications VALUES(NEW.candidate_id,txid_current(),current_setting('synchronous_commit'));
            RETURN NEW;
         END $$;
         CREATE TRIGGER {schema}_capture AFTER INSERT ON public.review_storage_candidates
            FOR EACH ROW WHEN (NEW.run_id='{run}') EXECUTE FUNCTION {schema}.record_publication();
         CREATE FUNCTION reject_output() RETURNS trigger LANGUAGE plpgsql SET search_path=pg_catalog AS
         $$ BEGIN RAISE EXCEPTION 'fixture output rejected' USING ERRCODE='23514'; END $$;
         CREATE TRIGGER {schema}_reject BEFORE INSERT ON public.review_storage_outputs
            FOR EACH ROW WHEN (NEW.access_scope_id='workflow-output:{run}/proposal_review_findings'
                AND NEW.body=convert_to('rejected','UTF8')) EXECUTE FUNCTION {schema}.reject_output()"
    ))).execute(&pg).await?;
    review_storage::install_backend(&pool, pg.clone()).await?;
    crate::pg_fixture::require_route(&pool, run, 1, review_storage::POSTGRES_BACKEND).await?;
    let mut requests = Vec::new();
    for index in 0..12 {
        requests
            .push(candidate(&pool, run, if index == 3 { "rejected" } else { "original" }).await?);
    }
    // Hold the only connection so the submissions overlap even on a quick server.
    let connection = pg.acquire().await?;
    let publications = futures_util::future::join_all(
        requests
            .iter()
            .map(|(c, values)| candidates::publish_postgres(&pool, c, values)),
    );
    tokio::pin!(publications);
    tokio::select! {
        _ = &mut publications => panic!("a publication finished without a PostgreSQL connection"),
        _ = tokio::time::sleep(Duration::from_millis(40)) => (),
    }
    drop(connection);
    let results = publications.await;
    for (index, result) in results.into_iter().enumerate() {
        assert_eq!(result.is_ok(), index != 3, "candidate {index}: {result:?}");
    }
    let (row_count, commits, synchronous): (i64, i64, bool) = sqlx::query_as(
        "SELECT count(*), count(DISTINCT publication_xid), bool_and(publication_sync = 'on')
         FROM public.review_storage_candidates c JOIN publications q USING (candidate_id)
         WHERE c.run_id=$1",
    )
    .bind(run.to_string())
    .fetch_one(&pg)
    .await?;
    assert_eq!(
        row_count, 11,
        "the failed candidate must roll back completely"
    );
    assert!(
        synchronous,
        "the session default must be overridden at publication"
    );
    assert!(
        commits < row_count,
        "used {commits} commits for {row_count} independent candidates"
    );
    eprintln!("PostgreSQL committed {row_count} independent candidates in {commits} synchronous transactions");
    let actual: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM public.review_storage_candidates WHERE run_id=$1"
    ).bind(run.to_string()).fetch_one(&pg).await?;
    assert_eq!(actual, row_count);
    let outputs: i64 = sqlx::query_scalar("SELECT count(*) FROM public.review_storage_outputs o
        JOIN public.review_storage_candidates c USING (candidate_id) WHERE c.run_id=$1")
        .bind(run.to_string()).fetch_one(&pg)
        .await?;
    assert_eq!(outputs, row_count);
    // A replay must compare the complete immutable identity and the stored
    // scope-qualified output, even when the manifest itself still matches.
    let (original, values) = &requests[0];
    candidates::publish_postgres(&pool, original, values).await?;
    let mut conflicting = original.clone();
    conflicting.request_hash.push('x');
    assert!(candidates::publish_postgres(&pool, &conflicting, values)
        .await
        .is_err());
    sqlx::query(
        "UPDATE public.review_storage_outputs SET access_scope_id = 'wrong' WHERE candidate_id = $1",
    )
    .bind(&original.candidate_id)
    .execute(&pg)
    .await?;
    assert!(candidates::publish_postgres(&pool, original, values)
        .await
        .is_err());
    drop_schema(admin, pg, schema).await
}

#[tokio::test]
#[ignore = "requires explicit isolated PostgreSQL fixture"]
async fn waiting_for_server_commit_and_losing_its_reply_never_acknowledge_preparation() -> Result<()>
{
    let (admin, pg, schema) = private_schema().await?;
    let (pool, run, _) = setup().await?;
    // Pause the server inside the outer COMMIT, after every INSERT, readback
    // and savepoint release has already succeeded. Only this schema sees it.
    let lock = (uuid::Uuid::new_v4().as_u128() % i32::MAX as u128) as i32;
    sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
        "CREATE FUNCTION hold_commit() RETURNS trigger LANGUAGE plpgsql AS
           $$ BEGIN PERFORM pg_advisory_xact_lock_shared(115, {lock}); RETURN NULL; END $$;
         CREATE CONSTRAINT TRIGGER {schema}_hold AFTER INSERT ON public.review_storage_candidates
            DEFERRABLE INITIALLY DEFERRED FOR EACH ROW
            WHEN (NEW.run_id='{run}') EXECUTE FUNCTION {schema}.hold_commit()"
    )))
    .execute(&pg)
    .await?;
    review_storage::install_backend(&pool, pg.clone()).await?;
    crate::pg_fixture::require_route(&pool, run, 1, review_storage::POSTGRES_BACKEND).await?;
    let mut blocker = admin.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock(115, $1)")
        .bind(lock)
        .execute(&mut *blocker)
        .await?;
    let mut requests = Vec::new();
    for _ in 0..8 {
        requests.push(candidate(&pool, run, "original").await?);
    }
    let connection = pg.acquire().await?;
    let publications: Vec<_> = requests
        .iter()
        .cloned()
        .map(|(c, values)| {
            let pool = pool.clone();
            tokio::spawn(async move { candidates::publish_postgres(&pool, &c, &values).await })
        })
        .collect();
    tokio::time::sleep(Duration::from_millis(40)).await;
    drop(connection);
    let mut terminated = std::collections::BTreeSet::new();
    tokio::time::timeout(Duration::from_secs(2), async {
        while publications.iter().any(|task| !task.is_finished()) {
            let pid: Option<i32> = sqlx::query_scalar(
                "SELECT l.pid FROM pg_locks l JOIN pg_stat_activity a ON a.pid = l.pid
                 WHERE l.locktype = 'advisory' AND l.classid = 115 AND l.objid::bigint = $1
                   AND NOT l.granted AND a.query = 'COMMIT'",
            )
            .bind(i64::from(lock))
            .fetch_optional(&admin)
            .await?;
            if let Some(pid) = pid {
                if terminated.is_empty() {
                    assert!(
                        publications.iter().all(|task| !task.is_finished()),
                        "returned while PostgreSQL was still committing"
                    );
                }
                // Terminate only sessions observed inside this fixture's COMMIT.
                if terminated.insert(pid) {
                    let stopped: bool = sqlx::query_scalar("SELECT pg_terminate_backend($1)")
                        .bind(pid)
                        .fetch_one(&admin)
                        .await?;
                    assert!(stopped);
                }
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        Ok::<(), sqlx::Error>(())
    })
    .await??;
    for publication in publications {
        assert!(
            publication.await?.is_err(),
            "lost COMMIT may never acknowledge success"
        );
    }
    assert!(
        terminated.len() > 0 && terminated.len() < requests.len(),
        "expected the server to be stopped inside at least one shared outer commit"
    );
    blocker.rollback().await?;
    let prior: i64 = sqlx::query_scalar("SELECT count(*) FROM public.review_storage_candidates WHERE run_id=$1")
        .bind(run.to_string()).fetch_one(&pg)
        .await?;
    assert_eq!(prior, 0);
    // Reconcile and replay through the original immutable identity.
    let (c, values) = &requests[0];
    candidates::publish_postgres(&pool, c, values).await?;
    candidates::publish_postgres(&pool, c, values).await?;
    let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM public.review_storage_candidates WHERE run_id=$1")
        .bind(run.to_string()).fetch_one(&pg)
        .await?;
    assert_eq!(rows, 1);
    // Large bodies bypass the bounded copy queue but require the same durable transaction.
    let (large, values) = candidate(&pool, run, &"x".repeat(1024 * 1024)).await?;
    candidates::publish_postgres(&pool, &large, &values).await?;
    let bytes: Vec<u8> =
        sqlx::query_scalar("SELECT body FROM public.review_storage_outputs WHERE candidate_id=$1")
            .bind(&large.candidate_id)
            .fetch_one(&pg)
            .await?;
    assert_eq!(bytes, values["proposal_review_findings"].as_bytes());
    drop_schema(admin, pg, schema).await
}
