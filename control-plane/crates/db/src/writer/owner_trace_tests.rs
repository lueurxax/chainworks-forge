#![cfg(test)]

use super::super::{class_a_operation, DbWriter};
use super::*;
use crate::write_class::{WriteClass, WriteLane, WriteOperation, WriteResult};
use std::collections::BTreeMap;
use std::time::Duration;
use tracing::{Event, Metadata, Subscriber};

fn fixture_owner(item: &str, store: &str, attempt: i64) -> WriteOwner {
    WriteOwner::new(
        ClaimKey {
            store: store.into(),
            item_id: item.into(),
            attempt,
        },
        vec!["diagnostic-fixture-run".into()],
    )
}

#[test]
fn trace_item_hash_is_bounded_and_matches_existing_writer_hash() {
    assert_eq!(trace_item_id("abc"), "ba7816bf8f01cfea");
    let raw = format!(
        "/private/fixture/store/{}?payload=fixture-only",
        "long-private-id".repeat(500)
    );
    let hashed = trace_item_id(&raw);
    assert_eq!(hashed, super::super::hash_idempotency_key(&raw));
    assert_eq!(hashed.len(), 16);
    assert!(hashed
        .bytes()
        .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()));
    assert!(!hashed.contains("private") && !hashed.contains("fixture"));
}

#[tokio::test(flavor = "current_thread")]
async fn diagnostic_capture_never_retains_an_owner_or_physical_permit() {
    let owner = fixture_owner("diagnostic-item", "/private/fixture/database", 7);
    let weak = Arc::downgrade(&owner.0);
    let root = owner.permit();
    let (snapshots, unchanged_strong_count, unchanged_physical_count) = owner
        .scope(async {
            let strong = Arc::strong_count(&owner.0);
            let active = owner.0.active.load(Ordering::Acquire);
            let snapshots = (0..10)
                .map(|_| diagnostic_current().unwrap())
                .collect::<Vec<_>>();
            (
                snapshots,
                Arc::strong_count(&owner.0) == strong,
                owner.0.active.load(Ordering::Acquire) == active,
            )
        })
        .await;
    drop(root);
    let drained = tokio::time::timeout(Duration::from_secs(2), owner.wait_drained())
        .await
        .is_ok();
    drop(owner);
    let owner_released_while_diagnostics_live = weak.upgrade().is_none();

    assert!(unchanged_strong_count && unchanged_physical_count && drained);
    assert!(owner_released_while_diagnostics_live);
    assert_eq!(snapshots.len(), 10);
    assert!(snapshots
        .iter()
        .all(|row| row.attempt == 7 && row.item_id_hash == trace_item_id("diagnostic-item")));
    let rendered = format!("{snapshots:?}");
    assert!(
        !rendered.contains("diagnostic-item")
            && !rendered.contains("/private/fixture/database")
            && !rendered.contains("diagnostic-fixture-run")
    );
}

#[tokio::test(flavor = "current_thread")]
async fn non_owner_is_absent_and_diagnostic_clock_is_shared_per_process() {
    assert_eq!(diagnostic_current(), None);
    let before = trace_mono_us();
    let native = std::thread::spawn(trace_mono_us).join().unwrap();
    tokio::task::yield_now().await;
    let after = trace_mono_us();
    assert!(before <= native && native <= after);
    assert_eq!(diagnostic_current(), None);
}

#[derive(Default)]
struct Spans {
    created: Vec<BTreeMap<String, String>>,
    entered: Vec<u64>,
}

/// Events keep the fields of the spans they happened in as `span.<field>`.
#[derive(Clone, Default)]
struct RecordedEvents(Arc<Mutex<Vec<BTreeMap<String, String>>>>, Arc<Mutex<Spans>>);

struct Fields(BTreeMap<String, String>);
impl tracing::field::Visit for Fields {
    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        self.0.insert(field.name().into(), format!("{value:?}"));
    }
    fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
        self.0.insert(field.name().into(), value.into());
    }
    fn record_u64(&mut self, field: &tracing::field::Field, value: u64) {
        self.0.insert(field.name().into(), value.to_string());
    }
    fn record_i64(&mut self, field: &tracing::field::Field, value: i64) {
        self.0.insert(field.name().into(), value.to_string());
    }
}
impl Subscriber for RecordedEvents {
    fn enabled(&self, _: &Metadata<'_>) -> bool {
        true
    }
    fn new_span(&self, attributes: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        let mut fields = Fields(BTreeMap::new());
        attributes.record(&mut fields);
        let mut spans = self.1.lock().unwrap();
        spans.created.push(fields.0);
        tracing::span::Id::from_u64(spans.created.len() as u64)
    }
    fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}
    fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}
    fn event(&self, event: &Event<'_>) {
        let mut fields = Fields(BTreeMap::new());
        event.record(&mut fields);
        let spans = self.1.lock().unwrap();
        for id in &spans.entered {
            for (name, value) in &spans.created[*id as usize - 1] {
                fields.0.insert(format!("span.{name}"), value.clone());
            }
        }
        self.0.lock().unwrap().push(fields.0);
    }
    fn enter(&self, id: &tracing::span::Id) {
        self.1.lock().unwrap().entered.push(id.into_u64());
    }
    fn exit(&self, id: &tracing::span::Id) {
        let mut spans = self.1.lock().unwrap();
        let at = spans.entered.iter().rposition(|open| *open == id.into_u64());
        spans.entered.remove(at.unwrap());
    }
}

async fn actual_cancelled_writer_case(class: WriteClass) {
    let root_dir = tempfile::tempdir().unwrap();
    let pool = crate::pg_fixture::open(&format!(
        "{}",
        root_dir.path().join("diagnostics.sqlite").display()
    ))
    .await
    .unwrap();
    sqlx::query("CREATE TABLE IF NOT EXISTS public.diagnostic_observation (
        store_id TEXT NOT NULL DEFAULT current_setting('chainworks.store_id'), value INTEGER NOT NULL)")
        .execute(&pool)
        .await
        .unwrap();
    let events = RecordedEvents::default();
    let records = events.0.clone();
    // Current-thread runtime keeps the actual writer actor and event dispatcher
    // on this thread. No global subscriber or production hook is installed.
    let dispatcher = tracing::subscriber::set_default(events);
    let writer = Arc::new(DbWriter::new(pool.clone()));
    let item_id = uuid::Uuid::new_v4().to_string();
    let store = pool_store_identity(&pool).unwrap();
    let owner = fixture_owner(&item_id, &store, 3);
    let root = owner.permit();
    let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
    let (release_tx, release_rx) = tokio::sync::oneshot::channel();
    let mut operation = class_a_operation(
        "test.owner_trace.actual",
        WriteLane::OperatorCommand,
        "diagnostic-write-fixture",
    );
    if class == WriteClass::B {
        operation = WriteOperation {
            class: WriteClass::B,
            lane: WriteLane::CoalescedProjection,
            operation_name: "test.owner_trace.actual",
            expected_rows: 1,
            batchable: true,
            barrier: false,
            deadline: WriteClass::B.default_deadline(),
            deadline_reason: None,
            idempotency_key: "diagnostic-write-fixture".into(),
            replay_policy: crate::write_class::ReplayPolicy::LastWriterWins,
            observed_at: None,
        };
    }
    let task_owner = owner.clone();
    let task_writer = writer.clone();
    let task = tokio::spawn(async move {
        task_owner
            .scope(task_writer.submit(operation, move |pool| async move {
                let _ = entered_tx.send(());
                let _ = release_rx.await;
                sqlx::query("INSERT INTO public.diagnostic_observation(value) VALUES (1)")
                    .execute(&pool)
                    .await?;
                Ok(1)
            }))
            .await
    });
    let entered = tokio::time::timeout(Duration::from_secs(5), entered_rx).await;
    task.abort();
    let caller = task.await;
    drop(root);
    let physically_retained_after_caller_drop = !owner.drained();
    let _ = release_tx.send(());
    let physical_drained = tokio::time::timeout(Duration::from_secs(5), owner.wait_drained())
        .await
        .is_ok();
    // Shutdown joins the actual writer, including result logging after the
    // physical OwnerContext drops. It is not replaced by a timing sleep.
    writer.shutdown().await;
    let rows = sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM public.diagnostic_observation WHERE store_id=current_setting('chainworks.store_id')")
        .fetch_one(&pool)
        .await;
    pool.close().await;
    let recorded = records.lock().unwrap().clone();
    drop(dispatcher);

    assert!(matches!(entered, Ok(Ok(()))));
    assert!(matches!(caller, Err(ref error) if error.is_cancelled()));
    assert!(physically_retained_after_caller_drop && physical_drained);
    assert_eq!(rows.unwrap(), 1);
    let relevant = recorded
        .iter()
        .filter(|row| {
            row.get("operation_name")
                .is_some_and(|s| s == "test.owner_trace.actual")
        })
        .collect::<Vec<_>>();
    let executing = relevant
        .iter()
        .find(|row| {
            row.get("message")
                .is_some_and(|s| s.contains("DbWriter: executing write"))
        })
        .unwrap();
    let committed = relevant
        .iter()
        .find(|row| {
            row.get("message")
                .is_some_and(|s| s.contains("DbWriter: committed"))
        })
        .unwrap();
    for event in [*executing, *committed] {
        assert_eq!(
            event.get("work_item_id_hash"),
            Some(&trace_item_id(&item_id))
        );
        assert_eq!(
            event.get("work_item_attempt").map(String::as_str),
            Some("3")
        );
        assert_eq!(
            event.get("write_id_hash"),
            Some(&super::super::hash_idempotency_key(
                "diagnostic-write-fixture"
            ))
        );
        for field in [
            "operation_name",
            "lane",
            "write_id_hash",
            "queue_wait_ms",
            "expected_rows",
        ] {
            assert!(
                event.contains_key(field),
                "lost existing trace field {field}"
            );
        }
        let submitted = event["submitted_mono_us"].parse::<u64>().unwrap();
        let at = event["event_mono_us"].parse::<u64>().unwrap();
        assert!(submitted <= at);
        assert!(!format!("{event:?}").contains(&store));
    }
    assert_eq!(
        executing["submitted_mono_us"],
        committed["submitted_mono_us"]
    );
    assert!(
        executing["event_mono_us"].parse::<u64>().unwrap()
            <= committed["event_mono_us"].parse::<u64>().unwrap()
    );
    assert_eq!(committed.get("actual_rows").map(String::as_str), Some("1"));
    assert!(committed.contains_key("tx_duration_ms"));
}

#[tokio::test(flavor = "current_thread")]
async fn queued_owner_diagnostics_survive_caller_drop_without_new_ownership() {
    actual_cancelled_writer_case(WriteClass::A).await;
    actual_cancelled_writer_case(WriteClass::B).await;
}

#[tokio::test(flavor = "current_thread")]
async fn a_lock_event_names_its_write_while_same_operations_overlap() {
    let pool = crate::pg_fixture::open("").await.unwrap();
    let events = RecordedEvents::default();
    let records = events.0.clone();
    let dispatcher = tracing::subscriber::set_default(events);
    let writer = Arc::new(DbWriter::new(pool.clone()));
    let write = |key: &'static str| {
        writer.submit(
            class_a_operation("test.overlap", WriteLane::OperatorCommand, key),
            move |pool| async move {
                let tx = crate::pool::begin_immediate_with_retry(&pool, "test.overlap").await?;
                tx.commit().await?;
                Ok(1)
            },
        )
    };
    let results = tokio::join!(write("first"), write("second"));
    writer.shutdown().await;
    pool.close().await;
    drop(dispatcher);
    assert_eq!(results, (WriteResult::Committed, WriteResult::Committed));

    let hash = super::super::hash_idempotency_key;
    let (mut begun, mut locked) = (Vec::new(), Vec::new());
    for event in records.lock().unwrap().iter() {
        let field = |name: &str| event.get(name).map_or("", String::as_str);
        if ![field("operation_name"), field("db_operation")].contains(&"test.overlap") {
            continue;
        }
        match field("message") {
            "DbWriter: executing write" => begun.push(field("write_id_hash").to_string()),
            "PostgreSQL write lock acquired" => locked.push(field("span.write_id_hash").to_string()),
            "DbWriter: committed" => assert_eq!(begun.len(), 2, "the writes did not overlap"),
            _ => {}
        }
    }
    assert_eq!(begun, [hash("first"), hash("second")]);
    locked.sort();
    begun.sort();
    assert_eq!(locked, begun);
}
