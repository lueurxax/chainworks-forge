use crate::{evidence_spool::sha256_hex, session_store, writer};
use anyhow::{Context, Result};
use sqlx::{PgPool};
use std::{sync::Arc, time::Duration};

const BODIES: [&[u8]; 2] = [&[0, 255, 37], &[32, 0, 128, 10]];

struct Fixture {
    _root: tempfile::TempDir,
    repository: PgPool,
    pg: PgPool,
    file: String,
    id: String,
}

async fn open_owner(file: &str) -> Result<PgPool> {
    let pool = crate::pg_fixture::open(file).await?;
    writer::register_shared_writer(&pool, Arc::new(writer::DbWriter::new(pool.clone()))).await?;
    Ok(pool)
}

impl Fixture {
    async fn new() -> Result<Self> {
        let pg = crate::pg_fixture::server().await?;
        let root = tempfile::tempdir()?;
        let file = format!(
            "{}",
            root.path().join("execution").display()
        );
        let repository = open_owner(&file).await?;
        crate::pg_fixture::require_owner(&repository, pg.clone()).await?;
        let id = session_store::get(&repository)
            .context("unbound fixture")?
            .id
            .clone();
        session_store::flush_execution(&repository).await?;
        Ok(Self {
            _root: root,
            repository,
            pg,
            file,
            id,
        })
    }

    async fn publish_batch(&self, bodies: &[&[u8]]) -> Result<()> {
        let mut tx = super::begin(&self.repository)
            .await?
            .context("no native transaction")?;
        for &bytes in bodies {
            sqlx::query(
                "INSERT INTO public.workflow_output_objects(store_id,sha256,size_bytes,inline_body)
                 VALUES($1,$2,octet_length($3::bytea),upper(encode($3::bytea,'hex')))",
            )
            .bind(&tx.id)
            .bind(sha256_hex(bytes))
            .bind(bytes)
            .execute(&mut *tx.pg)
            .await?;
        }
        tx.commit(None).await
    }

    async fn publish(&self) -> Result<i64> {
        self.publish_batch(&BODIES).await?;
        let stored: Vec<(String, Vec<u8>)> = sqlx::query_as(
            "SELECT sha256,decode(inline_body,'hex') FROM public.workflow_output_objects
             WHERE store_id=$1 ORDER BY size_bytes",
        )
        .bind(&self.id)
        .fetch_all(&self.pg)
        .await?;
        assert_eq!(stored, expected_objects(), "native objects after commit");
        let count:i64=sqlx::query_scalar("SELECT count(DISTINCT xmin::text) FROM public.workflow_output_objects
                WHERE store_id=$1").bind(&self.id).fetch_one(&self.pg).await?;
        assert_eq!(count,1,"native objects must share the same commit");
        Ok(stored.len() as i64)
    }

    async fn stored(&self)->Result<i64>{
        Ok(sqlx::query_scalar("SELECT count(*) FROM workflow_output_objects").fetch_one(&self.repository).await?)
    }
    async fn stop(&self) {
        if let Some(writer) = writer::shared_writer_for(&self.repository).await {
            writer.shutdown().await;
        }
        self.repository.close().await;
    }

    async fn reopen(&mut self) -> Result<()> {
        self.repository = open_owner(&self.file).await?;
        crate::pg_fixture::require_owner(&self.repository, self.pg.clone()).await
    }

    async fn finish(&self, high: i64) -> Result<()> {
        session_store::flush_execution(&self.repository).await?;
        assert_eq!(self.stored().await?,high);
        let audit:bool=sqlx::query_scalar(
            "SELECT to_regclass('public.publication_changes') IS NULL
                AND to_regclass('forge.publication_projection') IS NULL")
            .fetch_one(&self.repository).await?;
        assert!(audit);
        self.stop().await;
        sqlx::query("DELETE FROM public.session_stores WHERE store_id=$1")
            .bind(&self.id)
            .execute(&self.pg)
            .await?;
        self.pg.close().await;
        Ok(())
    }
}

fn expected_objects() -> Vec<(String, Vec<u8>)> {
    BODIES
        .iter()
        .map(|bytes| (sha256_hex(bytes), bytes.to_vec()))
        .collect()
}

#[tokio::test]
#[ignore = "requires explicit isolated PostgreSQL fixture"]
async fn waiting_control_sees_the_first_complete_publication_before_later_readers() -> Result<()> {
    let f=Fixture::new().await?;
    let store=session_store::get(&f.repository).unwrap();
    let mut native=super::standalone(&store).await?;
    sqlx::query("INSERT INTO public.workflow_output_objects(store_id,sha256,size_bytes,inline_body)
            VALUES($1,$2,1,'41')")
        .bind(&f.id).bind(sha256_hex(b"A")).execute(&mut *native.pg).await?;
    assert_eq!(f.stored().await?,0);
    let mut command=Box::pin(super::begin_control(&f.repository,"control_test"));
    assert!(futures_util::poll!(command.as_mut()).is_pending());
    let mut later=Box::pin(super::standalone(&store));
    assert!(futures_util::poll!(later.as_mut()).is_pending());
    native.commit(None).await?;
    let (mut tx,permit)=tokio::time::timeout(Duration::from_secs(2),command).await??;
    assert!(futures_util::poll!(later.as_mut()).is_pending());
    assert_eq!(sqlx::query_scalar::<_,i64>("SELECT count(*) FROM workflow_output_objects")
        .fetch_one(&mut *tx).await?,1);
    super::super::control::commit(&f.repository,tx).await?;
    drop(permit);
    tokio::time::timeout(Duration::from_secs(2),later).await??.rollback().await?;
    f.finish(1).await
}

#[tokio::test]
#[ignore = "requires explicit isolated PostgreSQL fixture"]
async fn one_native_commit_survives_two_restarts_without_replay() -> Result<()> {
    let mut f=Fixture::new().await?;
    f.publish().await?;
    let original:String=sqlx::query_scalar("SELECT DISTINCT xmin::text FROM public.workflow_output_objects
        WHERE store_id=$1").bind(&f.id).fetch_one(&f.pg).await?;
    for _ in 0..2 {
        f.stop().await;
        f.reopen().await?;
        let rows:Vec<(String,Vec<u8>,String)>=sqlx::query_as(
            "SELECT sha256,decode(inline_body,'hex'),xmin::text FROM public.workflow_output_objects
                WHERE store_id=$1 ORDER BY size_bytes").bind(&f.id).fetch_all(&f.pg).await?;
        assert_eq!(rows,expected_objects().into_iter().map(|(h,b)|(h,b,original.clone())).collect::<Vec<_>>());
    }
    f.finish(2).await
}

#[tokio::test]
#[ignore = "requires explicit isolated PostgreSQL fixture"]
async fn rejected_publication_rolls_back_the_whole_batch_before_retry() -> Result<()> {
    let mut f=Fixture::new().await?;
    assert!(f.publish_batch(&[BODIES[0],BODIES[0]]).await.is_err());
    assert_eq!(f.stored().await?,0);
    f.stop().await;
    f.reopen().await?;
    assert_eq!(f.stored().await?,0);
    f.publish().await?;
    f.finish(2).await
}

#[tokio::test]
#[ignore = "requires explicit isolated PostgreSQL fixture"]
async fn borrowed_command_connections_do_not_block_native_commit() -> Result<()> {
    let f=Fixture::new().await?;
    let mut held=Vec::new();
    for _ in 0..f.repository.options().get_max_connections(){
        held.push(f.repository.acquire().await?);
    }
    tokio::time::timeout(Duration::from_secs(2),f.publish()).await??;
    drop(held);
    f.finish(2).await
}

#[tokio::test]
#[ignore = "requires explicit isolated PostgreSQL fixture"]
async fn control_preserves_the_publication_sequence_through_commit() -> Result<()> {
    let f=Fixture::new().await?;
    let high=f.publish().await?;
    let (mut tx,permit)=super::begin_control(&f.repository,"control_test").await?;
    let mut later=Box::pin(super::begin(&f.repository));
    assert!(futures_util::poll!(later.as_mut()).is_pending());
    let count:i64=sqlx::query_scalar("SELECT count(*) FROM workflow_output_objects").fetch_one(&mut *tx).await?;
    assert_eq!(count,high);
    super::super::control::commit(&f.repository,tx).await?;
    assert!(futures_util::poll!(later.as_mut()).is_pending());
    drop(permit);
    later.await?.unwrap().rollback().await?;
    f.finish(high).await
}

#[tokio::test]
#[ignore = "requires explicit isolated PostgreSQL fixture"]
async fn control_keeps_its_turn_across_yield_to_an_earlier_reader() -> Result<()> {
    let f = Fixture::new().await?;
    let owner = session_store::get(&f.repository).context("unbound fixture")?;
    let access = &owner.authority.native.access;
    let earlier = access.read().await;
    let pool = f.repository.clone();
    let mut command = tokio::spawn(async move {
        super::begin_control(&pool, "publication.control_test").await
    });
    tokio::time::timeout(Duration::from_secs(2), async {
        while access.try_read().is_ok() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .context("command did not request exclusive admission")?;
    let mut later = Box::pin(access.read());
    assert!(futures_util::poll!(later.as_mut()).is_pending());
    // The earlier reader can acquire the physical writer even though the
    // command is waiting. A later publisher must not steal that command's turn.
    let physical = tokio::time::timeout(
        Duration::from_secs(2),
        f.repository.begin(),
    )
    .await
    .context("waiting command held the physical writer")??;
    physical.rollback().await?;
    drop(earlier);
    let (tx, permit) = tokio::select! {
        biased;
        _ = later.as_mut() => anyhow::bail!("later publisher overtook the waiting command"),
        result = &mut command => result??,
        _ = tokio::time::sleep(Duration::from_secs(2)) => anyhow::bail!("command stalled"),
    };
    assert!(futures_util::poll!(later.as_mut()).is_pending());
    tx.rollback().await?;
    drop(permit);
    drop(tokio::time::timeout(Duration::from_secs(2), later).await?);
    f.finish(0).await
}

#[tokio::test]
#[ignore = "requires explicit isolated PostgreSQL fixture"]
async fn control_orders_publication_before_requesting_a_local_connection() -> Result<()> {
    let f = Fixture::new().await?;
    let owner = session_store::get(&f.repository).context("unbound fixture")?;
    let access = &owner.authority.native.access;
    let earlier = access.read().await;
    let mut connections = Vec::new();
    for _ in 0..f.repository.options().get_max_connections() {
        connections.push(f.repository.acquire().await?);
    }
    let pool = f.repository.clone();
    let command = tokio::spawn(async move {
        super::begin_control(&pool, "publication.control_test").await
    });
    let reserved = tokio::time::timeout(Duration::from_secs(2), async {
        while access.try_read().is_ok() {
            tokio::task::yield_now().await;
        }
    })
    .await;
    // The control request must get in line behind the earlier reader even
    // when no connection is available. Leave that reader free to finish.
    let mut later = Box::pin(access.read());
    let overtook = futures_util::poll!(later.as_mut()).is_ready();
    drop(connections);
    drop(earlier);
    reserved.context("local checkout preceded publication ordering")?;
    assert!(!overtook, "publisher overtook control during pool contention");
    let (tx, permit) = tokio::time::timeout(Duration::from_secs(2), command).await???;
    assert!(futures_util::poll!(later.as_mut()).is_pending());
    tx.rollback().await?;
    drop(permit);
    drop(tokio::time::timeout(Duration::from_secs(2), later).await?);
    f.finish(0).await
}
