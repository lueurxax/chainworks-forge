use super::*;
use db::repos::review_source_access::ideas as projection;

async fn idea(pool: &SqlitePool, when: &str, body: &str) -> Result<IdeaId> {
    let idea = IdeaId::new();
    sqlx::query("INSERT INTO ideas(id,title,body,created_at) VALUES(?,'project',?,?)")
        .bind(idea.to_string())
        .bind(body)
        .bind(when)
        .execute(pool)
        .await?;
    Ok(idea)
}

async fn origin(pool: &SqlitePool, idea: IdeaId) -> Result<RunId> {
    let run = RunId::new();
    sqlx::query("INSERT INTO runs(id,idea_id,workflow_id,workflow_title,workspace_root,artifact_root,started_at,workflow_snapshot_json) VALUES(?,?,'wf','wf','unused','unused','now','{\"workflow\":{\"review_context_contract_version\":\"v1\"}}')")
        .bind(run.to_string()).bind(idea.to_string()).execute(pool).await?;
    Ok(run)
}

fn deny(run: RunId) -> PolicyRule {
    PolicyRule {
        recipient: Recipient::Principal {
            run_id: run,
            principal_id: "reader".into(),
        },
        source_name: "idea".into(),
        allowed: false,
    }
}

#[tokio::test]
async fn p113_idea_pages_skip_payloads_for_denied_candidates() -> Result<()> {
    let pool = db::pool::create_pool("sqlite::memory:").await?;
    let large = "retained original body ".repeat(48_000);
    let allowed = idea(&pool, "2026-03-01T00:00:00Z", &large).await?;
    let origins = [origin(&pool, allowed).await?, origin(&pool, allowed).await?];
    for _ in 0..69 {
        let denied = idea(&pool, "2026-02-01T00:00:00Z", "private body").await?;
        let source = origin(&pool, denied).await?;
        access::configure(&pool, source, 0, &[deny(source)]).await?;
    }
    let public = idea(&pool, "2026-01-01T00:00:00Z", "public body").await?;
    // Count each time SQLite actually evaluates the body column. The
    // comparison is on the cheap ID; the view returns the original bytes.
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    };
    let reads = Arc::new(AtomicUsize::new(0));
    {
        let mut conn = pool.acquire().await?;
        let counter = reads.clone();
        conn.lock_handle()
            .await?
            .create_collation("p113_count_body", move |a, b| {
                counter.fetch_add(1, Ordering::Relaxed);
                a.cmp(b)
            })?;
        sqlx::query("CREATE TEMP VIEW ideas AS SELECT rowid AS rowid,id,title,CASE WHEN id COLLATE p113_count_body='' THEN NULL ELSE body END AS body,workspace_root_path,project_key,status,created_at,archived_at FROM main.ideas")
            .execute(&mut *conn).await?;
    }
    // The eager select previously used by the protected list loads every body.
    assert_eq!(db::repos::ideas::list(&pool, false).await?.len(), 71);
    let eager = reads.swap(0, Ordering::Relaxed);
    assert_eq!(eager, 71);
    let rows = projection::read(&pool, None, false, "reader", |_| true).await?;
    assert_eq!(
        rows.iter().map(|row| row.id).collect::<Vec<_>>(),
        [allowed, public]
    );
    assert_eq!(rows[0].body, large);
    let permitted = reads.load(Ordering::Relaxed);
    assert_eq!(permitted, 2);
    eprintln!("71 candidates / 69 denied: eager body evaluations={eager}, admitted body evaluations={permitted}");
    let admissions: Vec<String> =
        sqlx::query_scalar("SELECT run_id FROM review_source_release_admissions")
            .fetch_all(&pool)
            .await?;
    assert_eq!(admissions.len(), 2);
    for origin in origins {
        assert!(admissions.contains(&origin.to_string()));
    }
    Ok(())
}

#[tokio::test]
async fn p113_idea_batch_deduplicates_shared_origins_and_rechecks_later_pages() -> Result<()> {
    let pool = db::pool::create_pool("sqlite::memory:").await?;
    let id = idea(&pool, "2026-02-01T00:00:00Z", "original").await?;
    let a = origin(&pool, id).await?;
    let b = origin(&pool, id).await?;
    let missing = RunId::new();
    let received =
        projection::admit_run_seeds(&pool, &[a, b, a, missing], "reader", |_| true).await?;
    assert_eq!(received, std::collections::HashSet::from([a, b]));
    let receipts: Vec<(String, String, String)> = sqlx::query_as(
        "SELECT run_id,recipient_json,sources_json FROM review_source_release_admissions",
    )
    .fetch_all(&pool)
    .await?;
    assert_eq!(receipts.len(), 2);
    for (run, who, sources) in receipts {
        assert_eq!(
            serde_json::from_str::<Recipient>(&who)?,
            Recipient::Principal {
                run_id: run.parse()?,
                principal_id: "reader".into()
            }
        );
        assert_eq!(
            serde_json::from_str::<Vec<access::SourceProvenance>>(&sources)?,
            [access::SourceProvenance::IdeaSeed {
                run_id: run.parse()?,
                idea_id: id
            }]
        );
    }
    access::configure(&pool, b, 0, &[deny(b)]).await?;
    assert!(
        projection::admit_run_seeds(&pool, &[a, b], "reader", |_| true)
            .await?
            .is_empty()
    );
    assert!(
        projection::admit_run_seeds(&pool, &[a, b], "another", |run| run == a)
            .await?
            .is_empty()
    );
    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM review_source_release_admissions")
        .fetch_one(&pool)
        .await?;
    assert_eq!(count, 2);
    Ok(())
}

#[tokio::test]
async fn p113_idea_reader_captures_outside_writer_and_rechecks_interleaved_revocation() -> Result<()>
{
    let dir = tempfile::tempdir()?;
    let url = format!(
        "sqlite://{}?mode=rwc",
        dir.path().join("ideas.sqlite").display()
    );
    let pool = db::pool::create_pool(&url).await?;
    db::writer::register_shared_writer(
        &pool,
        std::sync::Arc::new(db::writer::DbWriter::new(pool.clone())),
    )
    .await?;
    let id = idea(&pool, "2026-01-01T00:00:00Z", "retained secret").await?;
    let run = origin(&pool, id).await?;
    let mut revoke = pool.begin_with("BEGIN IMMEDIATE").await?;
    let captured = std::sync::Arc::new(tokio::sync::Notify::new());
    let reader = tokio::spawn({
        let pool = pool.clone();
        let captured = captured.clone();
        async move {
            projection::read(&pool, Some(id), true, "reader", move |_| {
                captured.notify_one();
                true
            })
            .await
        }
    });
    // The reader can select under WAL while another connection has the sole
    // writer. No admitted row is exposed before this writer commits its revoke.
    tokio::time::timeout(std::time::Duration::from_secs(10), captured.notified()).await?;
    sqlx::query("INSERT INTO review_source_access_policies(run_id,version,rules_json,updated_at) VALUES(?,1,?,'now')")
       .bind(run.to_string()).bind(serde_json::to_string(&[deny(run)])?).execute(&mut *revoke).await?;
    revoke.commit().await?;
    assert!(reader.await??.is_empty());
    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM review_source_release_admissions")
        .fetch_one(&pool)
        .await?;
    assert_eq!(count, 0);
    Ok(())
}

#[tokio::test]
async fn p113_idea_keyset_keeps_public_order_for_tied_timestamps() -> Result<()> {
    let pool = db::pool::create_pool("sqlite::memory:").await?;
    let ids = (1..=68u128)
        .rev()
        .map(|n| IdeaId::from(uuid::Uuid::from_u128(n)))
        .collect::<Vec<_>>();
    for id in &ids {
        sqlx::query("INSERT INTO ideas(id,title,body,created_at) VALUES(?,'project','body','2026-03-01T00:00:00Z')")
            .bind(id.to_string()).execute(&pool).await?;
    }
    origin(&pool, ids[0]).await?;
    let projected = projection::read(&pool, None, false, "reader", |_| true).await?;
    assert_eq!(projected.into_iter().map(|i| i.id).collect::<Vec<_>>(), ids);
    Ok(())
}
