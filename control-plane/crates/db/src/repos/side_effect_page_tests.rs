use super::*;
use domain::ids::{RunId, StageExecutionId};

#[tokio::test]
async fn side_effect_pages_seek_past_a_deep_equal_timestamp_prefix() -> Result<()> {
    let pool = crate::pg_fixture::registered("").await?;
    let first_run = RunId::new().to_string();
    let second_run = RunId::new().to_string();
    sqlx::query(
        "WITH RECURSIVE n(i) AS (VALUES(0) UNION ALL SELECT i+1 FROM n WHERE i<699)
         INSERT INTO side_effects(id,run_id,stage_execution_id,effect_kind,status,
              target_key,idempotency_key,request_fingerprint,created_at,updated_at)
         SELECT 'eff-'||lpad(i::text,4,'0'),CASE WHEN i<600 THEN $1 ELSE $2 END,$3,'git_commit',
                CASE WHEN i%4=3 THEN 'settled' ELSE 'needs_reconciliation' END,
                'target-'||lpad(i::text,4,'0'),'key-'||lpad(i::text,4,'0'),'request',$4,$4 FROM n",
    )
    .bind(&first_run)
    .bind(&second_run)
    .bind(StageExecutionId::new().to_string())
    .bind("2026-12-09T01:00:00Z")
    .execute(&pool)
    .await?;

    for analyzed in [false, true] {
        if analyzed {
            sqlx::query("ANALYZE public.publication_guards").execute(&pool).await?;
        }
        for scoped in [false, true] {
            for later in [false, true] {
                let sql = format!("EXPLAIN (ANALYZE,COSTS OFF) {}", unresolved_page_sql(scoped, later));
                let mut explain = sqlx::query(sqlx::AssertSqlSafe(sql.as_str())).bind(100);
                if scoped {
                    explain = explain.bind(&first_run);
                }
                if later {
                    explain = explain.bind("eff-0500");
                }
                let details: Vec<String> = explain
                    .fetch_all(&pool)
                    .await?
                    .iter()
                    .map(|r| r.get(0))
                    .collect();
                eprintln!("analyzed={analyzed} scoped={scoped} later={later}: {details:?}");
                assert!(details.iter().all(|d| !d.trim_start_matches([' ','-','>']).starts_with("Sort ")));
                let index = if scoped {
                    "idx_side_effects_unresolved_run_page"
                } else {
                    "idx_side_effects_unresolved_page"
                };
                let main = details
                    .iter()
                    .find(|d| d.contains(index))
                    .expect("ordered page index");
                assert!(main.contains("Index"),"{main}");
                if scoped || later {
                    let condition=details.iter().find(|row|row.contains("Index Cond")).expect("seek condition");
                    if scoped {assert!(condition.contains("run_id"),"{condition}");}
                    if later {assert!(condition.contains("created_at") && condition.contains(" > "),"{condition}");}
                }
            }
        }
    }
    for (scope, range) in [
        (None, 0..700),
        (Some(first_run.as_str()), 0..600),
        (Some(second_run.as_str()), 600..700),
    ] {
        let mut cursor = None;
        let mut ids = Vec::new();
        loop {
            let page = list_unresolved_page(&pool, scope, 100, cursor.as_ref()).await?;
            cursor = page.last().map(|r| r.id.clone());
            ids.extend(page.iter().map(|r| r.id.to_string()));
            if page.len() < 100 {
                break;
            }
        }
        let expected = range
            .filter(|i| i % 4 != 3)
            .map(|i| format!("eff-{i:04}"))
            .collect::<Vec<_>>();
        assert_eq!(ids, expected);
    }
    Ok(())
}
