use super::*;
use anyhow::ensure;
use std::sync::{
    atomic::{AtomicBool, AtomicU64, Ordering},
    Arc,
};
use tracing::{span, subscriber::Interest, Event, Metadata, Subscriber};


#[derive(Default)]
struct Work {
    recording: AtomicBool,
    queries: AtomicU64,
}

struct QueryCounter(Arc<Work>);
impl Subscriber for QueryCounter {
    fn enabled(&self, m: &Metadata<'_>) -> bool {
        m.target() == "sqlx::query"
    }
    fn register_callsite(&self, m: &'static Metadata<'static>) -> Interest {
        if self.enabled(m) {
            Interest::always()
        } else {
            Interest::never()
        }
    }
    fn new_span(&self, _: &span::Attributes<'_>) -> span::Id {
        span::Id::from_u64(1)
    }
    fn record(&self, _: &span::Id, _: &span::Record<'_>) {}
    fn record_follows_from(&self, _: &span::Id, _: &span::Id) {}
    fn event(&self, event: &Event<'_>) {
        if event.metadata().target() == "sqlx::query" && self.0.recording.load(Ordering::SeqCst) {
            self.0.queries.fetch_add(1, Ordering::SeqCst);
        }
    }
    fn enter(&self, _: &span::Id) {}
    fn exit(&self, _: &span::Id) {}
    fn max_level_hint(&self) -> Option<tracing::metadata::LevelFilter> {
        Some(tracing::metadata::LevelFilter::TRACE)
    }
}

const PAST:&str="2020-01-01T00:00:00Z";
const FUTURE:&str="2100-01-01T00:00:00Z";
fn now()->DateTime<Utc> { "2026-01-01T00:00:00.001000001Z".parse().unwrap() }

struct Fixture {
    pool:PgPool,
    store:Arc<crate::session_store::Store>,
}
impl Fixture {
    async fn new(invokes:i64,history:i64,running:i64) -> Result<Self> {
        let pool=crate::pg_fixture::registered("").await?;
        let store=crate::session_store::get(&pool).context("missing owner")?;
        for (prefix, count, kind, status, base) in [
            ("invoke",invokes,"invoke_agent","pending",0_i64),
            ("history",history,"steward_analysis","completed",invokes),
            ("running",running,"advance_run","running",advance::FIRST),
        ] {
            sqlx::query("INSERT INTO public.work_items
                (store_id,id,kind,payload_json,status,created_at,scheduled_at,attempt_count,queue_rowid)
                SELECT $1,$2::text||n::text,$3,'{}',$4,$5,$5,0,$6::bigint+n
                FROM generate_series(1::bigint,$7) n")
                .bind(&store.id).bind(prefix).bind(kind).bind(status).bind(PAST).bind(base).bind(count)
                .execute(&store.pg).await?;
        }
        Ok(Self{pool,store})
    }

    async fn insert(&self,id:&str,kind:&str,created:&str,due:&str) -> Result<()> {
        let mut tx=crate::writer::begin_repository_transaction(&self.pool,"work_items.enqueue").await?;
        sqlx::query("INSERT INTO work_items(id,kind,payload_json,status,created_at,scheduled_at,attempt_count)
                    VALUES($1,$2,'{}','pending',$3,$4,0)")
          .bind(id).bind(kind).bind(created).bind(due).execute(&mut **tx).await?;
        tx.commit().await?;
        Ok(())
    }

    async fn digest(&self) -> Result<String> {
        let value:String=sqlx::query_scalar("SELECT coalesce(jsonb_agg(to_jsonb(w) ORDER BY id),'[]')::text
            FROM work_items w").fetch_one(&self.pool).await?;
        Ok(crate::evidence_spool::sha256_hex(value.as_bytes()))
    }

    async fn claim(&self)-> Result<Option<WorkItem>> {
        claim_next_where_with_clock(&self.pool,NON_INVOKE_PREDICATE,now).await
    }
    async fn close(self) {
        if let Some(writer)=crate::writer::shared_writer_for(&self.pool).await {writer.shutdown().await;}
        self.pool.close().await;
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Mode{Original,Split,Candidate}

// The historical VM comparison runs on its sealed original source. On
// PostgreSQL measure the actual owner query in the same dispatch transaction
// as the independent repair / presence queries it subsumes. Compare complete
// ordered permits before allowing any claim to spend an attempt.
async fn measured(f:&Fixture,work:&Work,mode:Mode)->Result<(u64,u64,Vec<queue::Permit>)> {
    let digest=f.digest().await?;
    let mut pg=advance::begin(&f.store).await?;
    let before=crate::pg_fixture::transaction_reads(&mut pg).await?;
    work.queries.store(0,Ordering::SeqCst);
    work.recording.store(true,Ordering::SeqCst);
    let mut present=true;
    if mode==Mode::Split {
        present=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM public.work_items
            WHERE store_id=$1 AND status='pending' AND kind<>'invoke_agent')")
            .bind(&f.store.id).fetch_one(&mut *pg).await?;
    }
    let mut repair=false;
    if mode!=Mode::Candidate && present {
        let repairs:Vec<String>=sqlx::query_scalar("SELECT scheduled_at FROM public.work_items
             WHERE store_id=$1 AND status='pending' AND kind='startup_repair'
               AND scheduled_at COLLATE \"C\" <= $2")
             .bind(&f.store.id).bind(indexable_due_timestamp(now())).fetch_all(&mut *pg).await?;
        repair=repairs.iter().any(|stamp|DateTime::parse_from_rfc3339(stamp)
            .map_or(true,|t|t.with_timezone(&Utc)<=now()));
    }
    let mut permits=if present {
        queue::page(&mut pg,&f.store,queue::Lane::Coordinator,now(),DUE_METADATA_PAGE_SIZE,&[],&[]).await?
    } else {Vec::new()};
    if repair { permits.retain(|p|p.2=="startup_repair"); }
    work.recording.store(false,Ordering::SeqCst);
    let q=work.queries.load(Ordering::SeqCst);
    let scans=crate::pg_fixture::transaction_reads(&mut pg).await?-before;
    pg.rollback().await?;
    ensure!(work.queries.load(Ordering::SeqCst)==q && q>0 && scans>0,"invalid PG work observer");
    ensure!(digest==f.digest().await?);
    Ok((q,scans,permits))
}

fn counter() -> Result<Arc<Work>> {
    let work=Arc::new(Work::default());
    tracing::subscriber::set_global_default(QueryCounter(work.clone()))?;
    Ok(work)
}

#[tokio::test]
#[ignore="isolated SQLx observer"]
async fn empty_noninvoke_reduces_actual_sql_work()->Result<()> {
    let work=counter()?;
    for (invokes,history,running) in [(0,0,0),(1024,4096,8)] {
        let f=Fixture::new(invokes,history,running).await?;
        ensure!(f.claim().await?.is_none());
        for order in [[Mode::Original,Mode::Candidate],[Mode::Candidate,Mode::Original]] {
            let a=measured(&f,&work,order[0]).await?;
            let b=measured(&f,&work,order[1]).await?;
            let (o,c)=if order[0]==Mode::Original {(a,b)}else{(b,a)};
            eprintln!("PostgreSQL empty {invokes}/{history}/{running} {order:?} original={o:?} combined={c:?}");
            ensure!(o.2==c.2 && c.2.is_empty() && c.0<o.0 && c.1<o.1);
        }
        f.close().await;
    }
    Ok(())
}

#[tokio::test]
#[ignore="isolated SQLx observer"]
async fn combined_noninvoke_reduces_positive_sql_work()->Result<()> {
    use Mode::*;
    let work=counter()?;
    let mut outputs=Vec::new();
    for order in [[Original,Split,Candidate],[Candidate,Split,Original]] {
        let mut results=Vec::new();
        for mode in order {
            let f=Fixture::new(0,0,0).await?;
            f.insert("positive","steward_analysis",PAST,PAST).await?;
            results.push(measured(&f,&work,mode).await?);
            let item=f.claim().await?.context("no positive coordinator")?;
            ensure!(item.id=="positive" && item.attempt_count==1);
            outputs.push((serde_json::to_value(item)?,f.digest().await?));
            f.close().await;
        }
        if order[0]==Candidate {results.reverse();}
        let (o,s,c)=(&results[0],&results[1],&results[2]);
        eprintln!("PostgreSQL positive {order:?} original={o:?} split={s:?} combined={c:?}");
        ensure!(s.0==o.0+1 && c.0<s.0 && c.0<=o.0 && c.1<s.1);
        ensure!(c.2.len()==1 && o.2==s.2 && s.2==c.2);
    }
    ensure!(outputs.windows(2).all(|p|p[0]==p[1]));
    Ok(())
}

#[tokio::test]
async fn empty_noninvoke_guards_conservative_metadata_and_exact_errors()->Result<()> {
    let f=Fixture::new(2,0,0).await?;
    f.insert("future","unknown_kind",PAST,FUTURE).await?;
    f.insert("broken","steward_analysis","broken",PAST).await?;
    f.insert("corrupt","steward_analysis",PAST,"0000bad").await?;
    let before=f.digest().await?;
    ensure!(f.claim().await?.is_none() && before==f.digest().await?);
    f.insert("unknown","unknown_kind",PAST,PAST).await?;
    let before=f.digest().await?;
    let error=f.claim().await.expect_err("unknown coordinator claimed");
    ensure!(format!("{error:#}").contains("unknown_kind") && before==f.digest().await?);
    f.close().await;
    Ok(())
}

#[tokio::test]
async fn empty_noninvoke_guards_repair_generic_fifo_and_clock()->Result<()> {
    let f=Fixture::new(1,0,0).await?;
    for id in ["z","a"] {f.insert(id,"steward_analysis",PAST,PAST).await?;}
    f.insert("repair","startup_repair",PAST,"2026-01-01T00:00:00.001000002Z").await?;
    let first=f.claim().await?.unwrap();
    ensure!(first.id=="z");
    complete(&f.pool,&first.id).await?;
    let next=claim_next_where_with_clock(&f.pool,NON_INVOKE_PREDICATE,
        ||now()+chrono::Duration::nanoseconds(1)).await?.unwrap();
    ensure!(next.id=="repair" && f.claim().await?.is_none());
    complete(&f.pool,&next.id).await?;
    ensure!(f.claim().await?.unwrap().id=="a");
    f.close().await;
    Ok(())
}

#[tokio::test]
async fn empty_noninvoke_guards_broken_repair_blocks_dispatch()->Result<()> {
    let f=Fixture::new(0,0,0).await?;
    f.insert("broken","startup_repair",PAST,"0000").await?;
    f.insert("next","steward_analysis",PAST,PAST).await?;
    let digest=f.digest().await?;
    ensure!(f.claim().await?.is_none() && f.digest().await?==digest);
    f.close().await;
    Ok(())
}

#[tokio::test]
async fn empty_noninvoke_guards_gateway_errors_and_serialization()->Result<()> {
    let pool=crate::pg_fixture::open("").await?;
    let err=claim_next_non_invoke(&pool).await.unwrap_err();
    ensure!(format!("{err:#}").contains("shared DbWriter is not registered"));
    let writer=Arc::new(crate::writer::DbWriter::new(pool.clone()));
    crate::writer::register_shared_writer(&pool,writer.clone()).await?;
    writer.shutdown().await;
    let err=claim_next_non_invoke(&pool).await.unwrap_err();
    ensure!(format!("{err:#}").contains("shutdown_admission_denied"));
    pool.close().await;
    Ok(())
}

#[tokio::test]
async fn empty_noninvoke_guards_closed_lane_preserves_error()->Result<()> {
    let f=Fixture::new(0,0,0).await?;
    f.store.pg.close().await;
    ensure!(f.claim().await.is_err());
    f.close().await;
    Ok(())
}

#[tokio::test]
async fn empty_noninvoke_guards_concurrent_enqueue_after_negative_probe()->Result<()> {
    let f=Fixture::new(1,0,0).await?;
    let mut lock=advance::begin(&f.store).await?;
    let permits=queue::page(&mut lock,&f.store,queue::Lane::Coordinator,now(),1,&[],&[]).await?;
    ensure!(permits.is_empty());
    {
    let insert=f.insert("later","steward_analysis",PAST,PAST);
    tokio::pin!(insert);
    ensure!(tokio::time::timeout(std::time::Duration::from_millis(100),&mut insert).await.is_err());
    lock.rollback().await?;
    insert.await?;
    }
    ensure!(f.claim().await?.unwrap().id=="later");
    f.close().await;
    Ok(())
}

#[tokio::test]
async fn empty_noninvoke_guards_cancel_and_physical_owner_fences()->Result<()> {
    let f=Fixture::new(0,0,0).await?;
    f.insert("only","steward_analysis",PAST,PAST).await?;
    let lock=advance::begin(&f.store).await?;
    let digest=f.digest().await?;
    ensure!(tokio::time::timeout(std::time::Duration::from_millis(100),f.claim()).await.is_err());
    lock.rollback().await?;
    ensure!(digest==f.digest().await?);
    let (a,b)=tokio::try_join!(f.claim(),f.claim())?;
    ensure!(usize::from(a.is_some())+usize::from(b.is_some())==1);
    f.close().await;
    Ok(())
}

async fn selected(f:&Fixture)->Result<queue::Permit>{
    let mut tx=advance::begin(&f.store).await?;
    let page=queue::page(&mut tx,&f.store,queue::Lane::Coordinator,now(),1,&[],&[]).await?;
    tx.rollback().await?;
    Ok(page[0].clone())
}

#[tokio::test]
async fn empty_noninvoke_guards_rechecks_attempt_and_timestamp_bytes()->Result<()> {
    let f=Fixture::new(0,0,0).await?;
    f.insert("only","steward_analysis",PAST,PAST).await?;
    let permit=selected(&f).await?;
    let mut changed=permit.clone();
    changed.5+=1;
    let before=f.digest().await?;
    for key in [changed,{let mut k=permit; k.4=PAST.replace('Z',"+00:00"); k}] {
        ensure!(claim_other(&f.pool,&f.store,queue::Lane::Coordinator,key,now(),||false).await?.is_none());
        ensure!(f.digest().await?==before);
    }
    f.close().await;
    Ok(())
}

#[tokio::test]
async fn empty_noninvoke_guards_new_repair_invalidates_permit()->Result<()> {
    let f=Fixture::new(0,0,0).await?;
    f.insert("only","steward_analysis",PAST,PAST).await?;
    let permit=selected(&f).await?;
    f.insert("repair","startup_repair",PAST,PAST).await?;
    ensure!(claim_other(&f.pool,&f.store,queue::Lane::Coordinator,permit,now(),||false).await?.is_none());
    ensure!(f.claim().await?.unwrap().id=="repair");
    f.close().await;
    Ok(())
}

#[tokio::test]
async fn empty_noninvoke_guards_commit_failure_never_publishes_claim()->Result<()> {
    let f=Fixture::new(0,0,0).await?;
    f.insert("only","steward_analysis",PAST,PAST).await?;
    let name=format!("claim_{}",uuid::Uuid::new_v4().simple());
    // Restrict the deferred fault to this randomly generated fixture owner.
    let id=f.store.id.parse::<uuid::Uuid>()?;
    let body=format!("CREATE FUNCTION public.{name}() RETURNS trigger LANGUAGE plpgsql AS
        $$ BEGIN RAISE EXCEPTION 'injected_commit_failure'; END $$;
        CREATE CONSTRAINT TRIGGER {name} AFTER UPDATE ON public.work_items
        DEFERRABLE INITIALLY DEFERRED FOR EACH ROW WHEN (NEW.store_id='{id}')
        EXECUTE FUNCTION public.{name}()");
    sqlx::raw_sql(sqlx::AssertSqlSafe(body.as_str())).execute(&f.store.pg).await?;
    let before=f.digest().await?;
    let result=f.claim().await;
    let drop=format!("DROP FUNCTION public.{name}() CASCADE");
    sqlx::raw_sql(sqlx::AssertSqlSafe(drop.as_str())).execute(&f.store.pg).await?;
    ensure!(result.is_err() && before==f.digest().await?);
    f.close().await;
    Ok(())
}
