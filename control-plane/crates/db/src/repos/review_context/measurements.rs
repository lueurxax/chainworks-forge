//! Durable measurements at the provider boundary. An unreported token dimension
//! remains NULL on its call; counts distinguish known subtotals from zero usage.
use anyhow::{ensure, Result};
use domain::ids::{AgentExecutionId, RunId};
use serde_json::{json, Value};
use sqlx::{Row, SqliteConnection, SqlitePool};

#[derive(Clone)]
pub struct ProviderCall {
    pub run_id: RunId,
    pub agent_execution_id: AgentExecutionId,
    pub review_pass_id: Option<String>,
    pub input_generation: Option<i64>,
}

pub struct CallResult {
    pub duration_us: Option<i64>,
    pub send_state: &'static str,
    pub sent_at_us: Option<i64>,
    pub send_evidence: Option<&'static str>,
    pub provider_status: String,
    pub input_tokens: Option<i64>,
    pub output_tokens: Option<i64>,
    pub cached_input_tokens: Option<i64>,
}

impl ProviderCall {
    pub async fn begin(&self, pool: &SqlitePool, key: &str) -> Result<()> {
        let mut tx =
            crate::writer::begin_repository_transaction(pool, "review_provider_calls.begin")
                .await?;
        let inserted = sqlx::query(
            "INSERT INTO review_provider_calls
            (agent_execution_id,call_key,run_id,review_pass_id,input_generation,started_at_us)
            VALUES (?,?,?,?,?,?) ON CONFLICT(agent_execution_id,call_key) DO NOTHING",
        )
        .bind(self.agent_execution_id.to_string())
        .bind(key)
        .bind(self.run_id.to_string())
        .bind(&self.review_pass_id)
        .bind(self.input_generation)
        .bind(chrono::Utc::now().timestamp_micros())
        .execute(&mut **tx)
        .await?
        .rows_affected();
        ensure!(
            inserted == 1,
            "review provider call already dispatched; reconcile before retry"
        );
        tx.commit().await
    }

    pub async fn confirm_send(
        &self,
        pool: &SqlitePool,
        key: &str,
        sent_at_us: i64,
        evidence: &str,
        sample: Option<DeliverySample<'_>>,
    ) -> Result<()> {
        let mut tx =
            crate::writer::begin_repository_transaction(pool, "review_provider_calls.confirm_send")
                .await?;
        let rows = sqlx::query(
            "UPDATE review_provider_calls SET send_state='sent', sent_at_us=?,send_evidence=?
            WHERE agent_execution_id=? AND call_key=? AND provider_status IS NULL
              AND (sent_at_us IS NULL OR (sent_at_us=? AND send_evidence=?))",
        )
        .bind(sent_at_us)
        .bind(evidence)
        .bind(self.agent_execution_id.to_string())
        .bind(key)
        .bind(sent_at_us)
        .bind(evidence)
        .execute(&mut **tx)
        .await?
        .rows_affected();
        ensure!(rows == 1, "missing active review provider dispatch");
        if let Some(sample) = sample {
            sample.write(&mut tx, self.run_id).await?;
        }
        tx.commit().await
    }

    /// ACP sends cumulative, sometimes repeated or out-of-order dimensions.
    /// Keep a high-water mark per actual turn; absent dimensions stay unknown.
    pub async fn checkpoint_usage(
        &self,
        pool: &SqlitePool,
        key: &str,
        input: Option<i64>,
        output: Option<i64>,
        cached: Option<i64>,
    ) -> Result<()> {
        let mut tx = crate::writer::begin_repository_transaction(
            pool,
            "review_provider_calls.checkpoint_usage",
        )
        .await?;
        let rows=sqlx::query("UPDATE review_provider_calls SET
            input_tokens=COALESCE(MAX(input_tokens,?1),input_tokens,?1),
            output_tokens=COALESCE(MAX(output_tokens,?2),output_tokens,?2),
            cached_input_tokens=COALESCE(MAX(cached_input_tokens,?3),cached_input_tokens,?3)
            WHERE agent_execution_id=?4 AND call_key=?5 AND send_state='sent' AND provider_status IS NULL")
            .bind(input).bind(output).bind(cached)
            .bind(self.agent_execution_id.to_string()).bind(key).execute(&mut **tx).await?.rows_affected();
        ensure!(
            rows == 1,
            "missing confirmed, pending review provider call for usage checkpoint"
        );
        tx.commit().await
    }

    pub async fn finish(
        &self,
        pool: &SqlitePool,
        key: &str,
        result: CallResult,
        sample: Option<DeliverySample<'_>>,
    ) -> Result<()> {
        let mut tx =
            crate::writer::begin_repository_transaction(pool, "review_provider_calls.finish")
                .await?;
        let updated = sqlx::query(
            "UPDATE review_provider_calls SET duration_us=?1,provider_status=?2,
               input_tokens=COALESCE(MAX(input_tokens,?3),input_tokens,?3),
               output_tokens=COALESCE(MAX(output_tokens,?4),output_tokens,?4),
               cached_input_tokens=COALESCE(MAX(cached_input_tokens,?5),cached_input_tokens,?5),
               send_state=?6,sent_at_us=?7,send_evidence=?8
             WHERE agent_execution_id=?9 AND call_key=?10 AND provider_status IS NULL
                AND (sent_at_us IS NULL OR (sent_at_us=?7 AND send_evidence=?8))",
        )
        .bind(result.duration_us)
        .bind(result.provider_status)
        .bind(result.input_tokens)
        .bind(result.output_tokens)
        .bind(result.cached_input_tokens)
        .bind(result.send_state)
        .bind(result.sent_at_us)
        .bind(result.send_evidence)
        .bind(self.agent_execution_id.to_string())
        .bind(key)
        .execute(&mut **tx)
        .await?
        .rows_affected();
        ensure!(updated == 1, "missing or finalized review provider call");
        if let Some(sample) = sample {
            sample.write(&mut tx, self.run_id).await?;
        }
        tx.commit().await
    }
}

pub(super) const CALL_ROWS: &str = "SELECT c.*,a.stage_execution_id,a.status AS execution_status,
             s.attempt_number,a.agent_id,a.provider
          FROM review_provider_calls c JOIN agent_executions a ON a.id=c.agent_execution_id
          LEFT JOIN stage_executions s ON s.id=a.stage_execution_id
          WHERE c.run_id=? ORDER BY c.started_at_us,c.agent_execution_id,c.call_key";

pub(super) fn call_row(row: &sqlx::sqlite::SqliteRow, run: RunId) -> Value {
    let mut call = json!({
        "run_id":run, "agent_execution_id":row.get::<String,_>("agent_execution_id"),
        "call_key":row.get::<String,_>("call_key"),"review_pass_id":row.get::<Option<String>,_>("review_pass_id"),
        "input_generation":row.get::<Option<i64>,_>("input_generation"), "stage_execution_id":row.get::<Option<String>,_>("stage_execution_id"),
        "attempt_number":row.get::<Option<i64>,_>("attempt_number"), "agent_id":row.get::<String,_>("agent_id"),
        "provider":row.get::<String,_>("provider"), "started_at_us":row.get::<i64,_>("started_at_us"),
        "provider_status":row.get::<Option<String>,_>("provider_status"),
        "send_state":row.get::<String,_>("send_state"),"sent_at_us":row.get::<Option<i64>,_>("sent_at_us"),
        "send_evidence":row.get::<Option<String>,_>("send_evidence"),
        "execution_status":row.get::<String,_>("execution_status"),
    });
    for name in [
        "input_tokens",
        "output_tokens",
        "cached_input_tokens",
        "duration_us",
    ] {
        call[name] = json!(row.get::<Option<i64>, _>(name));
    }
    call
}

pub(super) async fn usage_summary(conn: &mut SqliteConnection, run: RunId) -> Result<Value> {
    let row=sqlx::query("SELECT COUNT(*) AS dispatch_attempt_count, COUNT(*) FILTER(WHERE send_state='sent') AS call_count,
        COUNT(*) FILTER(WHERE send_state='not_sent') AS not_sent_count, COUNT(*) FILTER(WHERE send_state='unknown') AS unknown_send_count,
        COUNT(*)-COUNT(provider_status) AS pending_calls,
        SUM(input_tokens) AS input_tokens, SUM(output_tokens) AS output_tokens,
        SUM(cached_input_tokens) AS cached_input_tokens, SUM(duration_us) AS duration_us,
        COUNT(input_tokens) AS input_reported_calls, COUNT(output_tokens) AS output_reported_calls,
        COUNT(cached_input_tokens) AS cached_input_reported_calls, COUNT(duration_us) AS timed_calls
        FROM review_provider_calls WHERE run_id=?").bind(run.to_string()).fetch_one(conn).await?;
    let mut result = json!({"calls":[]});
    for name in [
        "dispatch_attempt_count",
        "call_count",
        "not_sent_count",
        "unknown_send_count",
        "pending_calls",
        "input_reported_calls",
        "output_reported_calls",
        "cached_input_reported_calls",
        "timed_calls",
    ] {
        result[name] = json!(row.get::<i64, _>(name));
    }
    for name in [
        "input_tokens",
        "output_tokens",
        "cached_input_tokens",
        "duration_us",
    ] {
        result[name] = json!(row.get::<Option<i64>, _>(name));
    }
    Ok(result)
}

const DELIVERY_WINDOW: usize = 256;

/// One terminal sample for a logical attempt. Stable keys and timestamps make
/// repeated application idempotent, including redelivery after window eviction.
pub async fn observe_delivery(
    pool: &SqlitePool,
    run: RunId,
    stage: &str,
    key: &str,
    started_at_us: Option<i64>,
    finished_at_us: i64,
    outcome: &str,
) -> Result<()> {
    let mut tx =
        crate::writer::begin_repository_transaction(pool, "review_package_samples.observe").await?;
    DeliverySample {
        stage,
        key: key.into(),
        started_at_us,
        finished_at_us,
        outcome,
    }
    .write(&mut tx, run)
    .await?;
    tx.commit().await
}

pub struct DeliverySample<'a> {
    pub stage: &'a str,
    pub key: String,
    pub started_at_us: Option<i64>,
    pub finished_at_us: i64,
    pub outcome: &'a str,
}
impl DeliverySample<'_> {
    async fn write(&self, conn: &mut SqliteConnection, run: RunId) -> Result<()> {
        sqlx::query(
        "INSERT INTO review_package_samples
        (run_id,sample_key,stage_execution_id,started_at_us,finished_at_us,outcome,review_pass_id,accepted_review_generation)
        SELECT run_id,?,id,?,?,?,
            CASE WHEN json_valid(validation_failure_json) THEN json_extract(validation_failure_json,'$.review_pass_id') END,
            CASE WHEN json_valid(validation_failure_json) THEN json_extract(validation_failure_json,'$.accepted_review_generation') END
        FROM stage_executions WHERE id=? AND run_id=?
        ON CONFLICT(run_id,sample_key) DO NOTHING",
    )
    .bind(&self.key)
    .bind(self.started_at_us)
    .bind(self.finished_at_us)
    .bind(self.outcome)
    .bind(self.stage)
    .bind(run.to_string())
    .execute(&mut *conn)
    .await?;
        sqlx::query(
            "DELETE FROM review_package_samples WHERE run_id=? AND sample_key IN
        (SELECT sample_key FROM review_package_samples WHERE run_id=?
         ORDER BY finished_at_us DESC,sample_key DESC LIMIT -1 OFFSET ?)",
        )
        .bind(run.to_string())
        .bind(run.to_string())
        .bind(DELIVERY_WINDOW as i64)
        .execute(&mut *conn)
        .await?;
        Ok(())
    }
}

pub(super) async fn delivery_distribution(
    conn: &mut SqliteConnection,
    run: RunId,
) -> Result<Value> {
    let rows = sqlx::query(
        "SELECT p.*,s.attempt_number FROM review_package_samples p
        JOIN stage_executions s ON s.id=p.stage_execution_id WHERE p.run_id=?
        ORDER BY p.finished_at_us,p.sample_key",
    )
    .bind(run.to_string())
    .fetch_all(&mut *conn)
    .await?;
    let mut samples = Vec::with_capacity(rows.len());
    let mut released = Vec::new();
    let mut held = Vec::new();
    for row in rows {
        let start: Option<i64> = row.get("started_at_us");
        let end: i64 = row.get("finished_at_us");
        let duration = start.and_then(|us| end.checked_sub(us)).filter(|n| *n >= 0);
        let outcome: String = row.get("outcome");
        if let Some(duration) = duration {
            if outcome == "released" {
                released.push(duration);
            } else if outcome.ends_with("_hold") {
                held.push(duration);
            }
        }
        samples.push(json!({"run_id":run, "stage_execution_id":row.get::<String,_>("stage_execution_id"),
            "review_pass_id":row.get::<Option<String>,_>("review_pass_id"),
            "accepted_review_generation":row.get::<Option<i64>,_>("accepted_review_generation"),
            "sample_key":row.get::<String,_>("sample_key"),"attempt_number":row.get::<i64,_>("attempt_number"),
            "outcome":outcome,"started_at_us":start,"finished_at_us":end,"duration_us":duration}));
    }
    fn stats(mut durations: Vec<i64>) -> Value {
        durations.sort_unstable();
        let rank = (95 * durations.len()).div_ceil(100);
        json!({"count":durations.len(),"p95_us":rank.checked_sub(1).map(|i|durations[i])})
    }
    Ok(
        json!({"window_limit":DELIVERY_WINDOW,"sample_count":samples.len(),
        "scope":"package_assembly_start_through_final_authorized_adapter_release_including_queue",
        "released":stats(released),"held":stats(held),"samples":samples}),
    )
}
