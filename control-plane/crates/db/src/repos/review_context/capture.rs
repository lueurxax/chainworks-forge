//! Serialize the pinned SQLite read transaction in JSON object-key order. An
//! accepted decision or revision is decoded one row at a time; JSON beyond
//! the inline budget spills into an anonymous, process-private temporary file.
use anyhow::Result;
use domain::{ids::RunId, review_context::SourceReference};
use futures_util::TryStreamExt;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use sqlx::{Connection, SqliteConnection, SqlitePool};
use std::{
    collections::BTreeMap,
    io::{BufWriter, Seek, Write},
};
use tempfile::SpooledTempFile;

use super::{
    delivery, measurements, readback,
    snapshot::{INLINE_BYTES, PAGE_BYTES},
};

pub struct Capture {
    run: RunId,
    spool: BufWriter<SpooledTempFile>,
    size: usize,
    hash: Sha256,
    sources: BTreeMap<(String, i64), SourceReference>,
    source_limit: usize,
    totals: [u64; 3],
}

impl Write for Capture {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        let written = self.spool.write(bytes)?;
        self.hash.update(&bytes[..written]);
        self.size += written;
        Ok(written)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.spool.flush()
    }
}

impl Capture {
    pub fn sources(&self) -> Vec<SourceReference> {
        self.sources.values().cloned().collect()
    }
    pub fn into_value(mut self) -> Result<Value> {
        self.spool.rewind()?;
        Ok(serde_json::from_reader(std::io::BufReader::new(
            self.spool.get_mut(),
        ))?)
    }
    pub async fn freeze(mut self, pool: &SqlitePool) -> Result<Value> {
        if self.size <= INLINE_BYTES {
            return self.into_value();
        }
        self.spool.rewind()?;
        let digest = format!("{:x}", self.hash.clone().finalize());
        let manifest = json!({"schema_version":1,"run_id":self.run,"representation":"paged_json_v1",
            "snapshot_sha256":digest,"size_bytes":self.size,"page_bytes":PAGE_BYTES,
            "page_count":self.size.div_ceil(PAGE_BYTES),
            "answered_item_count":self.totals[0],"verified_item_count":self.totals[1],"reopened_item_count":self.totals[2]});
        let sources = self.sources();
        super::snapshot::persist(
            pool,
            self.run,
            &digest,
            self.size,
            &sources,
            self.spool.get_mut(),
        )
        .await?;
        Ok(manifest)
    }
    fn value(&mut self, value: &Value) -> Result<()> {
        super::snapshot::collect_sources(self.run, value, &mut self.sources, self.source_limit)?;
        serde_json::to_writer(self, value)?;
        Ok(())
    }
    fn field(&mut self, first: &mut bool, name: &str) -> Result<()> {
        self.separator(first)?;
        serde_json::to_writer(&mut *self, name)?;
        self.write_all(b":")?;
        Ok(())
    }
    fn separator(&mut self, first: &mut bool) -> Result<()> {
        if !*first {
            self.write_all(b",")?;
        }
        *first = false;
        Ok(())
    }
    async fn stored_values(&mut self, conn: &mut SqliteConnection, query: &'static str) -> Result<()> {
        self.write_all(b"[")?;
        let mut rows = sqlx::query_scalar::<_, String>(query)
            .bind(self.run.to_string())
            .fetch(conn);
        let mut first = true;
        while let Some(body) = rows.try_next().await? {
            self.separator(&mut first)?;
            self.value(&serde_json::from_str(&body)?)?;
        }
        self.write_all(b"]")?;
        Ok(())
    }
    async fn decision_history(&mut self, conn: &mut SqliteConnection, origin: &str) -> Result<()> {
        self.write_all(b"[")?;
        let mut rows=sqlx::query_as::<_,(String,String,String)>("SELECT payload_json,publication_json,receipt_json FROM review_item_decisions WHERE run_id=? AND source_review_pass_id=? ORDER BY review_pass_id,issuer_key,decision_id")
            .bind(self.run.to_string()).bind(origin).fetch(conn);
        let mut first = true;
        while let Some((decision, publication, receipt)) = rows.try_next().await? {
            self.separator(&mut first)?;
            self.write_all(b"{\"decision\":")?;
            self.value(&serde_json::from_str(&decision)?)?;
            self.write_all(b",\"publication\":")?;
            self.value(&serde_json::from_str(&publication)?)?;
            self.write_all(b",\"receipt\":")?;
            self.value(&serde_json::from_str(&receipt)?)?;
            self.write_all(b"}")?;
        }
        self.write_all(b"]")?;
        Ok(())
    }
    async fn events(&mut self, conn: &mut SqliteConnection, origin: &str) -> Result<()> {
        self.write_all(b"[")?;
        let mut rows=sqlx::query("SELECT * FROM review_item_events WHERE run_id=? AND source_review_pass_id=? ORDER BY event_id")
            .bind(self.run.to_string()).bind(origin).fetch(conn);
        let mut first = true;
        while let Some(row) = rows.try_next().await? {
            self.separator(&mut first)?;
            self.value(&serde_json::to_value(readback::event(&row)?)?)?;
        }
        self.write_all(b"]")?;
        Ok(())
    }
    async fn passes(&mut self, conn: &mut SqliteConnection) -> Result<()> {
        self.write_all(b"[")?;
        let mut cursor: Option<String> = None;
        while let Some((origin,id))=sqlx::query_as::<_,(String,String)>("SELECT source_review_pass_id,review_pass_id FROM review_context_heads WHERE run_id=?1 AND (?2 IS NULL OR source_review_pass_id>?2) ORDER BY source_review_pass_id LIMIT 1")
            .bind(self.run.to_string()).bind(&cursor).fetch_optional(&mut *conn).await? {
            if cursor.is_some(){self.write_all(b",")?;}
            let pass=readback::current_pass(conn,self.run,&origin,&id).await?;
            for (counter,add) in self.totals.iter_mut().zip([pass.answered_item_count,pass.verified_item_count,pass.reopened_item_count]) {
                *counter=counter.checked_add(add).ok_or_else(||anyhow::anyhow!("review count overflow"))?;
            }
            let pass=serde_json::to_value(pass)?;
            self.write_all(b"{")?;
            let mut first=true;
            for (key,value) in pass.as_object().unwrap(){
                self.field(&mut first,key)?;
                match key.as_str() {
                    "decisions"=>self.decision_history(conn,&origin).await?,
                    "history"=>self.events(conn,&origin).await?,
                    _=>self.value(value)?,
                }
            }
            self.write_all(b"}")?;
            cursor=Some(origin);
        }
        self.write_all(b"]")?;
        Ok(())
    }
    async fn usage(&mut self, conn: &mut SqliteConnection) -> Result<()> {
        let summary = measurements::usage_summary(conn, self.run).await?;
        self.write_all(b"{")?;
        let mut first = true;
        for (name, value) in summary.as_object().unwrap() {
            self.field(&mut first, name)?;
            if name == "calls" {
                self.write_all(b"[")?;
                let mut first_call = true;
                let mut rows = sqlx::query(measurements::CALL_ROWS)
                    .bind(self.run.to_string())
                    .fetch(&mut *conn);
                while let Some(row) = rows.try_next().await? {
                    self.separator(&mut first_call)?;
                    self.value(&measurements::call_row(&row, self.run))?;
                }
                self.write_all(b"]")?;
            } else {
                self.value(value)?;
            }
        }
        self.write_all(b"}")?;
        Ok(())
    }
}

pub async fn capture(pool: &SqlitePool, run: RunId) -> Result<Capture> {
    let mut conn = pool.acquire().await?;
    let mut tx = conn.begin().await?;
    let capture = capture_conn(&mut tx, run).await?;
    tx.commit().await?;
    Ok(capture)
}
pub(super) async fn capture_conn(conn: &mut SqliteConnection, run: RunId) -> Result<Capture> {
    let versions: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM workflow_output_versions WHERE run_id=?")
            .bind(run.to_string())
            .fetch_one(&mut *conn)
            .await?;
    let mut capture = Capture {
        run,
        spool: BufWriter::new(tempfile::spooled_tempfile(INLINE_BYTES)),
        size: 0,
        hash: Sha256::new(),
        sources: BTreeMap::new(),
        source_limit: usize::try_from(versions)?,
        totals: [0; 3],
    };
    // Match canonical serde_json::Value (sorted keys), including its byte digest.
    capture.write_all(b"{\"delivery\":")?;
    capture.value(&delivery::delivery(conn, run).await?)?;
    capture.write_all(b",\"delivery_distribution\":")?;
    capture.value(&measurements::delivery_distribution(conn, run).await?)?;
    capture.write_all(b",\"item_revisions\":")?;
    capture.stored_values(conn,"SELECT payload_json FROM review_item_revisions WHERE run_id=? ORDER BY source_review_pass_id,item_id,item_revision").await?;
    capture.write_all(b",\"passes\":")?;
    capture.passes(conn).await?;
    capture.write_all(b",\"provider_usage\":")?;
    capture.usage(conn).await?;
    capture.write_all(b",\"run_id\":")?;
    capture.value(&json!(run))?;
    capture.write_all(b",\"runtime_shadows\":")?;
    capture.stored_values(conn,"SELECT result_json FROM review_context_shadow_results WHERE run_id=? ORDER BY shadow_id").await?;
    capture.write_all(b",\"schema_version\":1}")?;
    capture.flush()?;
    Ok(capture)
}
