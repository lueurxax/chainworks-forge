#![cfg(test)]

use super::*;
use crate::write_class::{ReplayPolicy, WriteClass, WriteLane, WriteOperation, WriteResult};
use std::{collections::BTreeMap, task::Poll};
use tracing::{Event, Metadata, Subscriber};

type Fields = BTreeMap<String, String>;
#[derive(Clone, Default)]
struct Recorded(Arc<Mutex<Vec<Fields>>>);
struct Values { fields: Fields, strict: bool, forbidden: Vec<String> }
impl Values {
    fn new(strict: bool) -> Self { Self { fields: Fields::new(), strict, forbidden: vec![] } }
    fn numeric(name: &str) -> bool {
        matches!(name, "event_version" | "event_mono_us" | "worker_seq" | "turn_seq" | "queue_family_seq"
            | "hint_generation" | "actor_seq" | "queue_wait_ms" | "expected_rows" | "actual_rows"
            | "submitted_mono_us" | "tx_duration_ms" | "work_item_attempt" | "configured_fallback_us"
            | "elapsed_us" | "reaped_count" | "live_owner_ids" | "live_owner_runs" | "timestamp_skip_count"
            | "deadline_ms" | "hint_generation_at_registration" | "hint_generation_at_wait_entry" | "hint_generation_at_wait_exit")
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
        self.0.lock().unwrap().push(row);
    }
    fn enter(&self, _: &tracing::span::Id) {}
    fn exit(&self, _: &tracing::span::Id) {}
}
fn is_event(row: &Fields, code: &str) -> bool {
    row.get("target").is_some_and(|s| s == "chainworks_queue_diagnostic")
        && row.get("diagnostic_event").is_some_and(|s| s == code)
}
fn operation(name: &'static str, key: String, class: WriteClass) -> WriteOperation {
    WriteOperation {
        class,
        lane: if class == WriteClass::B { WriteLane::CoalescedProjection } else { WriteLane::CriticalBarrier },
        operation_name: name,
        expected_rows: 1,
        batchable: class == WriteClass::B,
        barrier: class == WriteClass::A,
        deadline: class.default_deadline(),
        deadline_reason: None,
        idempotency_key: key,
        replay_policy: if class == WriteClass::B { ReplayPolicy::LastWriterWins } else { ReplayPolicy::NaturalKey },
        observed_at: None,
    }
}

#[tokio::test(flavor = "current_thread")]
async fn queue_turn_diagnostics_writer_actor_store_and_class_b_winner_are_unambiguous() {
    let directory = tempfile::tempdir().unwrap();
    let pool = crate::pg_fixture::open(&format!("{}", directory.path().join("queue-turn.sqlite").display())).await.unwrap();
    let recorded = Recorded::default();
    let scope = tracing::subscriber::set_default(recorded.clone());
    let first = Arc::new(DbWriter::new(pool.clone()));
    let second = Arc::new(DbWriter::new(pool.clone()));
    let store = owner::pool_store_identity(&pool).unwrap();
    let store_hash = owner::trace_item_id(&store);
    let one = uuid::Uuid::new_v4().to_string();
    let two = uuid::Uuid::new_v4().to_string();
    let mut created = vec![];
    for (writer, id, label) in [(&first, one.clone(), "test.queue_turn.actor_one"),
        (&second, two.clone(), "test.queue_turn.actor_two")] {
        let key = uuid::Uuid::new_v4().to_string();
        let at = Utc::now().to_rfc3339();
        let result = writer.submit(operation(label, key, WriteClass::A), move |pool| async move {
            let changed = sqlx::query("INSERT INTO ideas(id,title,body,created_at) VALUES($1,$2,$3,$4)")
                .bind(id).bind("initial").bind("diagnostic fixture").bind(at).execute(&pool).await?;
            Ok(changed.rows_affected() as u32)
        }).await;
        created.push(result);
    }
    let shared_key = uuid::Uuid::new_v4().to_string();
    let old_id = one.clone();
    let new_id = one.clone();
    let mut old = Box::pin(first.submit(operation("test.queue_turn.class_b", shared_key.clone(), WriteClass::B), move |pool| async move {
        let changed = sqlx::query("UPDATE ideas SET title=$1 WHERE id=$2").bind("coalesced-away")
            .bind(old_id).execute(&pool).await?;
        Ok(changed.rows_affected() as u32)
    }));
    let mut new = Box::pin(first.submit(operation("test.queue_turn.class_b", shared_key.clone(), WriteClass::B), move |pool| async move {
        let changed = sqlx::query("UPDATE ideas SET title=$1 WHERE id=$2").bind("retained-winner")
            .bind(new_id).execute(&pool).await?;
        Ok(changed.rows_affected() as u32)
    }));
    // Poll each original submit once without yielding to a flush task. These
    // real futures insert/replace the actual Class B buffer, in this order.
    let old_polled = std::future::poll_fn(|cx| Poll::Ready(old.as_mut().poll(cx))).await;
    let new_polled = std::future::poll_fn(|cx| Poll::Ready(new.as_mut().poll(cx))).await;
    let old_pending = matches!(&old_polled, Poll::Pending);
    let new_pending = matches!(&new_polled, Poll::Pending);
    let entries = first.coalescing.lock().unwrap().drain_all();
    first.flush_entries_to_lane(entries).await;
    // Retain immediate validation/admission results and still drain both writers.
    // Never poll a completed async fn again.
    let old_result = match old_polled { Poll::Ready(result) => result, Poll::Pending => old.await };
    let new_result = match new_polled { Poll::Ready(result) => result, Poll::Pending => new.await };
    first.shutdown().await;
    second.shutdown().await;
    let titles: std::result::Result<Vec<(String, String)>, _> = sqlx::query_as(
        "SELECT id,title FROM ideas WHERE id IN ($1,$2) ORDER BY id").bind(&one).bind(&two).fetch_all(&pool).await;
    pool.close().await;
    let rows = recorded.0.lock().unwrap().clone();
    drop(scope);
    assert!(created.into_iter().all(|result| matches!(result, WriteResult::Committed)));
    assert!(old_pending && new_pending);
    assert!(matches!(old_result, WriteResult::Coalesced));
    assert!(matches!(new_result, WriteResult::Committed));
    let titles = titles.unwrap();
    assert_eq!(titles.len(), 2);
    assert!(titles.iter().any(|(id, title)| id == &one && title == "retained-winner"));
    assert!(titles.iter().any(|(id, title)| id == &two && title == "initial"));
    // Preserve all old writer trace fields and messages before evaluating the
    // new diagnostic contract; baseline missing events cannot mask normal work.
    for name in ["test.queue_turn.actor_one", "test.queue_turn.actor_two", "test.queue_turn.class_b"] {
        let legacy = rows.iter().filter(|row| row.get("operation_name").is_some_and(|s| s == name)
            && row.get("message").is_some_and(|s| s == "DbWriter: executing write" || s == "DbWriter: committed")).collect::<Vec<_>>();
        assert_eq!(legacy.len(), 2);
        for row in legacy {
            for field in ["operation_name", "lane", "write_id_hash", "queue_wait_ms", "expected_rows"] {
                assert!(row.contains_key(field), "lost existing writer field {field}");
            }
        }
    }
    assert!(rows.iter().all(|row| !row.contains_key("_forbidden_field_count")),
        "new diagnostic target exposed forbidden metadata fields: {rows:?}");
    let terminals = rows.iter().filter(|row| is_event(row, "writer_terminal")
        && row.get("outcome").is_some_and(|s| s == "committed")).collect::<Vec<_>>();
    let mut actors = vec![];
    let mut events_ok = terminals.len() == 3;
    for name in ["test.queue_turn.actor_one", "test.queue_turn.actor_two", "test.queue_turn.class_b"] {
        let matching = terminals.iter().filter(|row| row.get("operation_name").is_some_and(|s| s == name)).collect::<Vec<_>>();
        events_ok &= matching.len() == 1;
        if let Some(terminal) = matching.first() {
            actors.push(terminal.get("actor_seq").cloned());
            events_ok &= terminal.get("store_hash") == Some(&store_hash);
            for code in ["writer_submit", "writer_execute"] {
                events_ok &= rows.iter().any(|row| is_event(row, code)
                    && row.get("operation_name").is_some_and(|s| s == name)
                    && row.get("actor_seq") == terminal.get("actor_seq")
                    && row.get("store_hash") == terminal.get("store_hash"));
            }
        }
    }
    events_ok &= actors.len() == 3 && actors.iter().all(Option::is_some)
        && actors[0] != actors[1] && actors[0] == actors[2];
    events_ok &= rows.iter().filter(|row| row.get("target").is_some_and(|s| s == "chainworks_queue_diagnostic"))
        .all(|row| !row.contains_key("worker_seq") && !row.contains_key("turn_seq") && !format!("{row:?}").contains(&store));
    assert!(events_ok, "queue_turn_diagnostic_writer_identity_missing_after_real_drain: {rows:?}");
}
