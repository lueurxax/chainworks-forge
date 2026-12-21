use super::{BOUND_PARTNERS, LEGACY_CONNECT, LEGACY_GIT};
use anyhow::Result;

#[tokio::test]
async fn native_release_partner_lookups_stay_bounded() -> Result<()> {
    let pool = crate::pg_fixture::registered("").await?;
    let mut conn = pool.acquire().await?;
    sqlx::raw_sql(
        "INSERT INTO public.publication_guards(store_id,relation,identity,facts)
          SELECT current_setting('chainworks.store_id'),r,'stage',
                 jsonb_build_object('id','stage','run_id','run','stage_id','release')
          FROM unnest(ARRAY['control_stage_executions','stage_executions']) AS r;
         INSERT INTO public.publication_guards(store_id,relation,identity,facts)
          SELECT current_setting('chainworks.store_id'),'control_side_effects',id,
             jsonb_build_object('id',id,'run_id','run','stage_execution_id','stage',
                                'effect_kind',kind,'target_key',target)
          FROM (VALUES ('git','git_push','refs/heads/main'),
               ('build','connect_upload','connect:prod:target:'||lpad(to_hex(123456),64,'0')),
               ('first','git_commit','unused'),('partner','git_push','bound')) AS s(id,kind,target);
         INSERT INTO public.publication_guards(store_id,relation,identity,facts)
          VALUES(current_setting('chainworks.store_id'),'control_native_release_effect_basis',
                 'partner',jsonb_build_object('effect_id','partner','first_effect_id','first'));",
    ).execute(&mut *conn).await?;
    let checksum = format!("{:064x}", 123456);
    for deep in [false, true] {
        if deep {
            sqlx::raw_sql(
                "INSERT INTO public.publication_guards(store_id,relation,identity,facts)
                 SELECT current_setting('chainworks.store_id'),'control_side_effects','other'||i,
                   jsonb_build_object('id','other'||i,'run_id','run','stage_execution_id','stage',
                     'effect_kind',CASE WHEN i%2=1 THEN 'git_push' ELSE 'connect_upload' END,
                     'target_key',CASE WHEN i%2=1 THEN 'refs/heads/other'||i
                                       ELSE 'connect:other:'||lpad(to_hex(i),64,'0') END)
                 FROM generate_series(1,10000) AS i;
                 INSERT INTO public.publication_guards(store_id,relation,identity,facts)
                 SELECT current_setting('chainworks.store_id'),'control_native_release_effect_basis',
                      'other'||i,jsonb_build_object('effect_id','other'||i,'first_effect_id','git')
                 FROM generate_series(1,10000) AS i;",
            ).execute(&mut *conn).await?;
        }
        sqlx::query("ANALYZE public.publication_guards").execute(&mut *conn).await?;
        for (sql, target, id) in [
            (BOUND_PARTNERS, "first", "partner"),
            (LEGACY_GIT, "refs/heads/main", "git"),
            (LEGACY_CONNECT, checksum.as_str(), "build"),
        ] {

            let plan_sql = format!("EXPLAIN (ANALYZE,FORMAT JSON) {sql}");
            let plan = sqlx::query_scalar::<_,serde_json::Value>(sqlx::AssertSqlSafe(plan_sql.as_str()));
            let query = sqlx::query_scalar::<_,String>(sql);
            let (query, plan) = if sql == BOUND_PARTNERS {
                (query.bind(target), plan.bind(target))
            } else {
                (query.bind("run").bind(target).bind("stage"),
                 plan.bind("run").bind(target).bind("stage"))
            };
            assert_eq!(query.fetch_all(&mut *conn).await?, vec![id]);
            let json = plan.fetch_one(&mut *conn).await?;
            let visits = crate::pg_fixture::plan_visits(&json[0]["Plan"]);
            assert!(visits < 150, "unrelated partners consumed {visits} visits: {json}");
        }
    }
    Ok(())
}
