#![cfg(test)]

use super::*;
use std::collections::BTreeMap;
use tracing::{Event, Metadata, Subscriber};

const TARGET: &str = "chainworks_queue_diagnostic";
type Fields = BTreeMap<String, String>;

#[derive(Clone, Default)]
struct Recorded {
    rows: Arc<Mutex<Vec<Fields>>>,
    changed: Arc<tokio::sync::Notify>,
}
struct Values { fields: Fields, strict: bool, forbidden: Vec<String> }
impl Values {
    fn new(strict: bool) -> Self { Self { fields: Fields::new(), strict, forbidden: vec![] } }
    fn numeric(name: &str) -> bool {
        matches!(name, "event_version" | "event_mono_us" | "worker_seq" | "turn_seq" | "queue_family_seq"
            | "hint_generation" | "actor_seq" | "queue_wait_ms" | "expected_rows" | "actual_rows"
            | "submitted_mono_us" | "tx_duration_ms" | "work_item_attempt" | "configured_fallback_us"
            | "elapsed_us" | "reaped_count" | "live_owner_ids" | "live_owner_runs" | "timestamp_skip_count"
            | "claim_prefix_count" | "claim_prefix_index" | "deadline_ms" | "hint_generation_at_registration" | "hint_generation_at_wait_entry" | "hint_generation_at_wait_exit")
    }
    fn allowed(name: &str) -> bool {
        Self::numeric(name) || matches!(name, "message" | "diagnostic_event" | "store_hash" | "operation_name"
            | "lane" | "class" | "write_id_hash" | "idempotency_key_hash" | "work_item_id_hash"
            | "kind" | "outcome" | "reason" | "quarantine_code" | "cap_reason" | "due_repair"
            | "result_ok" | "drained" | "hint_sent")
    }
    fn reject(&mut self, name: &str) {
        if self.strict { self.forbidden.push(name.chars().filter(char::is_ascii).take(64).collect()); }
    }
    fn text(&mut self, name: &str, value: &str) {
        if !Self::allowed(name) { self.reject(name); return; }
        if name == "message" {
            if matches!(value, "DbWriter: executing write" | "DbWriter: committed") {
                self.fields.insert(name.into(), value.into());
            }
            return;
        }
        let valid = if Self::numeric(name) {
            value.parse::<i128>().is_ok()
        } else if matches!(name, "store_hash" | "write_id_hash" | "idempotency_key_hash" | "work_item_id_hash") {
            (name == "store_hash" && value == "unknown") || (value.len() == 16 && value.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)))
        } else {
            value.len() <= 128 && !value.is_empty()
                && value.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
        };
        if valid { self.fields.insert(name.into(), value.into()); }
        else { self.reject(name); self.fields.insert(name.into(), "invalid_value".into()); }
    }
    fn finish(mut self) -> Fields {
        if !self.forbidden.is_empty() {
            self.fields.insert("_forbidden_field_count".into(), self.forbidden.len().to_string());
            self.fields.insert("_forbidden_field_names".into(), self.forbidden.join(","));
        }
        self.fields
    }
}
impl tracing::field::Visit for Values {
    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        if !Self::allowed(field.name()) { self.reject(field.name()); return; }
        self.text(field.name(), &format!("{value:?}"));
    }
    fn record_str(&mut self, field: &tracing::field::Field, value: &str) { self.text(field.name(), value); }
    fn record_u64(&mut self, field: &tracing::field::Field, value: u64) { self.text(field.name(), &value.to_string()); }
    fn record_i64(&mut self, field: &tracing::field::Field, value: i64) { self.text(field.name(), &value.to_string()); }
    fn record_bool(&mut self, field: &tracing::field::Field, value: bool) { self.text(field.name(), &value.to_string()); }
}
impl Subscriber for Recorded {
    fn enabled(&self, metadata: &Metadata<'_>) -> bool {
        matches!(metadata.target(), "chainworks_queue_diagnostic" | "db::writer")
    }
    fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id { tracing::span::Id::from_u64(1) }
    fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}
    fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}
    fn event(&self, event: &Event<'_>) {
        let target = event.metadata().target();
        if !matches!(target, "chainworks_queue_diagnostic" | "db::writer") { return; }
        let mut values = Values::new(target == "chainworks_queue_diagnostic");
        event.record(&mut values);
        let mut row = values.finish();
        if target == "db::writer" && !row.contains_key("message") { return; }
        row.insert("target".into(), target.into());
        self.rows.lock().unwrap().push(row);
        self.changed.notify_one();
    }
    fn enter(&self, _: &tracing::span::Id) {}
    fn exit(&self, _: &tracing::span::Id) {}
}
impl Recorded {
    async fn wait_original_claim_commits(&self, minimum: usize) -> bool {
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let ready = self.changed.notified();
                let count = self.rows.lock().unwrap().iter().filter(|row| {
                    row.get("operation_name").is_some_and(|s| matches!(s.as_str(), "work_items.claim_next" | "work_items.claim_noninvoke_prefix"))
                        && row.get("message").is_some_and(|s| s == "DbWriter: committed")
                }).count();
                if count >= minimum { return; }
                ready.await;
            }
        }).await.is_ok()
    }
}
fn is_event(row: &Fields, code: &str) -> bool {
    row.get("target").is_some_and(|s| s == TARGET)
        && row.get("diagnostic_event").is_some_and(|s| s == code)
}
fn has(rows: &[Fields], code: &str) -> bool { rows.iter().any(|row| is_event(row, code)) }
fn complete_turns(rows: &[Fields]) -> bool {
    let turns = rows.iter().filter(|row| is_event(row, "turn_enter")).collect::<Vec<_>>();
    !turns.is_empty() && turns.iter().all(|entered| {
        let key = (entered.get("worker_seq"), entered.get("turn_seq"));
        key.0.is_some() && key.1.is_some() && rows.iter().filter(|row| {
            (is_event(row, "turn_result") || is_event(row, "turn_aborted"))
                && (row.get("worker_seq"), row.get("turn_seq")) == key
        }).count() == 1
    })
}

#[tokio::test(flavor = "current_thread")]
async fn queue_turn_diagnostics_idle_loop_reports_real_none_wait_and_shutdown() {
    let observed = Recorded::default();
    let scope = tracing::subscriber::set_default(observed.clone());
    let (_directory, pool, writer, executor, _) = advance_progress_tests::fixture(0).await;
    let mut runner = { let executor = executor.clone(); tokio::spawn(async move { executor.run_loop().await }) };
    // This waits only on existing writer commit messages, never on a new event
    // missing from the RED baseline. Two real empty turns cross the old wait.
    let claims_completed = observed.wait_original_claim_commits(2).await;
    let drained = executor.shutdown_advances(Duration::from_secs(5)).await;
    let runner_joined = tokio::time::timeout(Duration::from_secs(5), &mut runner).await;
    if runner_joined.is_err() { runner.abort(); let _ = runner.await; }
    writer.shutdown().await;
    let durable_rows = sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM work_items").fetch_one(&pool).await;
    pool.close().await;
    let rows = observed.rows.lock().unwrap().clone();
    drop(scope);
    assert!(claims_completed && drained && matches!(runner_joined, Ok(Ok(()))), "original idle loop did not finish and drain");
    assert_eq!(durable_rows.unwrap(), 0);
    assert!(rows.iter().all(|row| !row.contains_key("_forbidden_field_count")),
        "new diagnostic target exposed forbidden metadata fields: {rows:?}");
    let events_ok = complete_turns(&rows)
        && ["recovery_enter", "recovery_return", "recovery_skipped", "waiter_created", "waiter_enabled",
            "claim_enter", "admission_acquired", "reap_begin", "reap_end", "claim_call_begin", "claim_call_return",
            "wait_enter", "wait_exit", "shutdown"].iter().all(|code| has(&rows, code))
        && rows.iter().any(|row| is_event(row, "claim_branch")
            && row.get("reason").is_some_and(|s| s == "noninvoke_probe_empty"))
        && rows.iter().any(|row| is_event(row, "claim_call_return")
            && row.get("outcome").is_some_and(|s| s == "none"))
        && rows.iter().any(|row| is_event(row, "wait_exit")
            && row.get("reason").is_some_and(|s| s == "timer")
            && row.get("configured_fallback_us").is_some_and(|s| s == "100000"));
    assert!(events_ok, "queue_turn_diagnostic_idle_events_missing_after_real_drain: {rows:?}");
}

#[tokio::test(flavor = "current_thread")]
async fn queue_turn_diagnostics_real_owned_advance_and_quarantine_keep_exact_outcomes() {
    let observed = Recorded::default();
    let scope = tracing::subscriber::set_default(observed.clone());
    let (_directory, pool, writer, executor, runs) = advance_progress_tests::fixture(1).await;
    let run = runs[0];
    let original_id = format!("advance-{run}");
    let malformed_id = uuid::Uuid::new_v4().to_string();
    let malformed = serde_json::json!({"schema_version":"advance_run_payload.v1", "run_id":run,
        "enqueue_reason":"not_a_known_reason"});
    executor.work_queue.enqueue_with_id(malformed_id.clone(), WorkItemKind::AdvanceRun,
        Some(run), None, malformed.clone()).await.unwrap();
    let mut runner = { let executor = executor.clone(); tokio::spawn(async move { executor.run_loop().await }) };
    let durable: Result<()> = tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            let original = work_items::find_by_id(&pool, &original_id).await?.context("original item disappeared")?;
            let quarantined = work_items::find_by_id(&pool, &malformed_id).await?.context("malformed item disappeared")?;
            if original.status == WorkItemStatus::Completed && quarantined.status == WorkItemStatus::Failed { return Ok::<(), anyhow::Error>(()); }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }).await.context("original work/quarantine did not finish").and_then(|result| result);
    let drained = executor.shutdown_advances(Duration::from_secs(5)).await;
    let runner_joined = tokio::time::timeout(Duration::from_secs(5), &mut runner).await;
    if runner_joined.is_err() { runner.abort(); let _ = runner.await; }
    writer.shutdown().await;
    let original = work_items::find_by_id(&pool, &original_id).await;
    let quarantined = work_items::find_by_id(&pool, &malformed_id).await;
    let state: std::result::Result<String, _> = sqlx::query_scalar("SELECT status FROM runs WHERE id=$1")
        .bind(run.to_string()).fetch_one(&pool).await;
    pool.close().await;
    let rows = observed.rows.lock().unwrap().clone();
    drop(scope);
    durable.unwrap();
    assert!(drained && matches!(runner_joined, Ok(Ok(()))), "real AdvanceRun physical shutdown did not finish");
    let original = original.unwrap().unwrap();
    let quarantined = quarantined.unwrap().unwrap();
    assert_eq!(original.status, WorkItemStatus::Completed);
    assert_eq!(original.attempt_count, 1);
    assert_eq!(state.unwrap(), "failed");
    assert_eq!(quarantined.status, WorkItemStatus::Failed);
    assert_eq!(quarantined.attempt_count, 0);
    assert_eq!(quarantined.last_error.as_deref(), Some("advance_run_payload_invalid_enqueue_reason"));
    assert_eq!(serde_json::from_str::<serde_json::Value>(&quarantined.payload_json).unwrap(), malformed);
    let claimed_hash = db::writer::owner::trace_item_id(&original_id);
    let quarantined_hash = db::writer::owner::trace_item_id(&malformed_id);
    assert!(rows.iter().all(|row| !row.contains_key("_forbidden_field_count")),
        "new diagnostic target exposed forbidden metadata fields: {rows:?}");
    let events_ok = complete_turns(&rows)
        && rows.iter().any(|row| is_event(row, "claim_branch")
            && row.get("reason").is_some_and(|s| s == "claimed")
            && row.get("work_item_id_hash") == Some(&claimed_hash)
            && row.get("work_item_attempt").is_some_and(|s| s == "1"))
        && rows.iter().any(|row| is_event(row, "claim_branch")
            && row.get("reason").is_some_and(|s| s == "quarantine")
            && row.get("work_item_id_hash") == Some(&quarantined_hash)
            && row.get("quarantine_code").is_some_and(|s| s == "advance_run_payload_invalid_enqueue_reason"))
        && rows.iter().any(|row| is_event(row, "claim_branch")
            && row.get("reason").is_some_and(|s| s == "sql_no_eligible"))
        && rows.iter().filter(|row| is_event(row, "claim_branch")
            && row.get("reason").is_some_and(|s| s == "sql_no_eligible"))
            .all(|row| row.get("cap_reason").is_some_and(|s| s == "unknown"))
        && rows.iter().any(|row| is_event(row, "writer_execute") && row.contains_key("worker_seq") && row.contains_key("turn_seq"));
    assert!(events_ok, "queue_turn_diagnostic_claim_events_missing_after_real_drain: {rows:?}");
}

// Reuse the same privacy-filtered legacy writer recorder for the separate
// durable-prefix contract tests; existing assertions and capture stay unchanged.
pub(super) fn claim_prefix_recorder() -> (
    impl Subscriber + Clone,
    impl Fn() -> Vec<BTreeMap<String, String>> + Clone,
) {
    let recorded = Recorded::default();
    let snapshot = recorded.clone();
    (recorded, move || snapshot.rows.lock().unwrap().clone())
}
