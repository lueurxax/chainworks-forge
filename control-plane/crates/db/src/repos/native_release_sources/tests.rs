use super::{BOUND_PARTNERS, LEGACY_CONNECT, LEGACY_GIT};
use anyhow::Result;
use sqlx::{Connection, SqliteConnection};
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc,
};

#[tokio::test]
async fn native_release_partner_lookups_stay_bounded() -> Result<()> {
    let mut conn = SqliteConnection::connect("sqlite::memory:").await?;
    sqlx::raw_sql("CREATE TABLE side_effects(id TEXT PRIMARY KEY,run_id TEXT,effect_kind TEXT,target_key TEXT,stage_execution_id TEXT);
        CREATE TABLE stage_executions(id TEXT PRIMARY KEY,run_id TEXT,stage_id TEXT);").execute(&mut conn).await?;
    sqlx::raw_sql(include_str!(
        "../../../migrations/131_native_release_effect_basis.sql"
    ))
    .execute(&mut conn)
    .await?;
    sqlx::raw_sql(
        "INSERT INTO stage_executions VALUES ('stage','run','release');
        INSERT INTO side_effects VALUES ('git','run','git_push','refs/heads/main','stage'),
        ('build','run','connect_upload','connect:prod:target:'||printf('%064x',123456),'stage'),
        ('first','run','git_commit','unused','stage'),('partner','run','git_push','bound','stage');
        INSERT INTO native_release_effect_basis VALUES ('partner','[]','first');",
    )
    .execute(&mut conn)
    .await?;
    let checksum = format!("{:064x}", 123456);
    for deep in [false, true] {
        if deep {
            sqlx::raw_sql("WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<10000)
                INSERT INTO side_effects SELECT 'other'||i,'run',CASE WHEN i%2 THEN 'git_push' ELSE 'connect_upload' END,
                CASE WHEN i%2 THEN 'refs/heads/other'||i ELSE 'connect:other:'||printf('%064x',i) END,'stage' FROM n;
                INSERT INTO native_release_effect_basis SELECT id,'[]','git' FROM side_effects WHERE id LIKE 'other%';").execute(&mut conn).await?;
        }
        for (sql, target, id) in [
            (BOUND_PARTNERS, "first", "partner"),
            (LEGACY_GIT, "refs/heads/main", "git"),
            (LEGACY_CONNECT, checksum.as_str(), "build"),
        ] {
            let count = Arc::new(AtomicUsize::new(0));
            let steps = count.clone();
            conn.lock_handle().await?.set_progress_handler(1, move || {
                steps.fetch_add(1, Ordering::Relaxed);
                true
            });
            let query = sqlx::query_scalar::<_, String>(sql);
            let query = if sql == BOUND_PARTNERS {
                query.bind(target)
            } else {
                query.bind("run").bind(target).bind("stage")
            };
            let ids = query.fetch_all(&mut conn).await?;
            conn.lock_handle().await?.remove_progress_handler();
            assert_eq!(ids, vec![id]);
            assert!(
                count.load(Ordering::Relaxed) < 150,
                "unrelated partners consumed {} VM instructions",
                count.load(Ordering::Relaxed)
            );
        }
    }
    Ok(())
}
