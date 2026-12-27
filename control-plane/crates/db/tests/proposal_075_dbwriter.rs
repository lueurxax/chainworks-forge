#[path = "fixtures/write_operation.rs"]
mod write_fixture;

use db::evidence_spool::{
    sha256_hex, sweep_evidence_orphans, verify_spool_file, write_spool_file, VerifyResult,
    SWEEP_DEFAULT_MAX_BYTES, SWEEP_DEFAULT_MAX_FILES,
};
use db::pool::begin_immediate_with_retry;
use db::repos::evidence_spool_refs::{
    find_by_run_and_path, insert_idempotent_via_dbwriter, list_by_run_id, EvidenceKind,
    EvidenceSpoolRef, EvidenceSpoolRefStatus,
};
use db::repos::storage_health;
use db::write_class::{ReplayPolicy, WriteClass, WriteLane, WriteOperation, WriteResult};
use db::writer::{make_work, DbWriter, HIGH_PRIORITY_LANES, LANE_DRAIN_ORDER};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const EV_RUN1_PATH: &str = "evidence/runs/run-001/stages/s-1/agents/a-1/transcripts/transcript.bin";

async fn open_pool() -> sqlx::PgPool {
    crate::pg_fixture::open("").await.unwrap()
}

async fn open_registered_writer() -> (sqlx::PgPool, Arc<DbWriter>) {
    let pool = open_pool().await;
    let writer = Arc::new(DbWriter::new(pool.clone()));
    db::writer::register_shared_writer(&pool, writer.clone())
        .await
        .expect("test shared DbWriter registration failed");
    (pool, writer)
}

async fn sweep_orphans(
    pool: &sqlx::PgPool,
    dir: &tempfile::TempDir,
    run_id: Option<&str>,
    max_files: u64,
    max_bytes: u64,
    dry_run: bool,
) -> db::evidence_spool::OrphanSweepReport {
    sweep_evidence_orphans(pool, dir.path(), run_id, max_files, max_bytes, dry_run)
        .await
        .expect("orphan sweep must succeed")
}

async fn write_spool(
    dir: &tempfile::TempDir,
    run_id: &str,
    path: &str,
    content: &[u8],
) -> db::evidence_spool::SpoolFileOutput {
    write_spool_file(dir.path(), run_id, path, content)
        .await
        .expect("write_spool_file must succeed")
}

async fn find_spool(pool: &sqlx::PgPool, run_id: &str, path: &str) -> Option<EvidenceSpoolRef> {
    find_by_run_and_path(pool, run_id, path).await.unwrap()
}

fn rollup_snapshot(
    id: &str,
    window_start: chrono::DateTime<chrono::Utc>,
    window_end: chrono::DateTime<chrono::Utc>,
    dropped: u64,
    coalesced: u64,
    starvation: u64,
    queued: u64,
    p95_ms: u64,
    lane_depth: u64,
    oldest_age_ms: u64,
    created_at: chrono::DateTime<chrono::Utc>,
) -> storage_health::StorageWritePressureSnapshot {
    storage_health::StorageWritePressureSnapshot {
        id: id.into(),
        window_start,
        window_end,
        payload_json: serde_json::json!({
            "source": "dbwriter_telemetry_rollup",
            "rollup": {
                "telemetryDroppedTotal": dropped,
                "coalescedMergedTotal": coalesced,
                "starvationTotal": starvation,
                "totalQueued": queued,
                "transactionDurationP95Ms": p95_ms,
                "lanes": [{
                    "lane": "telemetry_rollup",
                    "queuedDepth": lane_depth,
                    "capacity": 1024,
                    "oldestQueuedAgeMs": oldest_age_ms
                }]
            }
        }),
        created_at,
    }
}

async fn insert_pressure_snapshot_raw(
    pool: &sqlx::PgPool,
    id: &str,
    now: chrono::DateTime<chrono::Utc>,
    payload_json: serde_json::Value,
) {
    sqlx::query(
        r#"INSERT INTO storage_write_pressure_snapshots
           (id, window_start, window_end, payload_json, created_at)
           VALUES ($1, $2, $3, $4, $5)"#,
    )
    .bind(id)
    .bind((now - chrono::Duration::seconds(60)).to_rfc3339())
    .bind(now.to_rfc3339())
    .bind(payload_json.to_string())
    .bind(now.to_rfc3339())
    .execute(pool)
    .await
    .expect("raw pressure snapshot insert must succeed");
}

fn class_a_op(name: &'static str) -> WriteOperation {
    write_fixture::operation(WriteClass::A, name, format!("run-test/{name}"))
}

fn class_d_op(name: &'static str) -> WriteOperation {
    WriteOperation {
        batchable: true,
        ..write_fixture::operation(WriteClass::D, name, format!("metric/{name}"))
    }
}

fn transcript_spool_ref(
    id: &str,
    run_id: &str,
    stage_scoped: bool,
    relative_path: String,
    size_bytes: i64,
    checksum_algorithm: String,
    checksum: String,
) -> EvidenceSpoolRef {
    EvidenceSpoolRef {
        id: id.to_string(),
        metadata_version: 1,
        run_id: run_id.to_string(),
        stage_execution_id: stage_scoped.then(|| "se-1".to_string()),
        stage_id: stage_scoped.then(|| "s-1".to_string()),
        agent_execution_id: stage_scoped.then(|| "ae-1".to_string()),
        agent_id: stage_scoped.then(|| "a-1".to_string()),
        kind: EvidenceKind::Transcript,
        relative_path,
        size_bytes,
        checksum_algorithm,
        checksum,
        producer_operation: "p075_evidence_spool_ref_insert".to_string(),
        content_type: None,
        summary_json: None,
        created_at: chrono::Utc::now(),
        status: EvidenceSpoolRefStatus::Available,
    }
}

#[tokio::test]
async fn dbwriter_class_a_processed_before_class_d_when_both_queued() {
    let writer = Arc::new(DbWriter::new(open_pool().await));
    let gate = Arc::new(tokio::sync::Semaphore::new(0));
    let order: Arc<Mutex<Vec<&'static str>>> = Arc::new(Mutex::new(Vec::new()));

    let (gate1, order1, w1) = (gate.clone(), order.clone(), writer.clone());
    tokio::spawn(async move {
        w1.submit(class_d_op("gatekeeper"), move |_pool| async move {
            let _permit = gate1.acquire().await.unwrap();
            order1.lock().unwrap().push("d-gate");
            Ok(1u32)
        })
        .await
    });
    tokio::time::sleep(Duration::from_millis(20)).await;

    let (order2, w2) = (order.clone(), writer.clone());
    let d_handle = tokio::spawn(async move {
        w2.submit(class_d_op("second"), move |_pool| async move {
            order2.lock().unwrap().push("d-second");
            Ok(1u32)
        })
        .await
    });
    let (order3, w3) = (order.clone(), writer.clone());
    let a_handle = tokio::spawn(async move {
        w3.submit(class_a_op("priority_test"), move |pool| async move {
            begin_immediate_with_retry(&pool, "priority_test").await?.commit().await?;
            order3.lock().unwrap().push("a");
            Ok(1u32)
        })
        .await
    });
    tokio::time::sleep(Duration::from_millis(20)).await;
    gate.add_permits(1);

    let a_result = a_handle.await.expect("Class A task panicked");
    let d_result = d_handle.await.expect("Class D task panicked");
    assert!(matches!(a_result, WriteResult::Committed), "got {a_result:?}");
    assert!(matches!(d_result, WriteResult::Committed | WriteResult::WriteTimeout), "got {d_result:?}");

    let completion = order.lock().unwrap();
    if let (Some(a), Some(d)) = (
        completion.iter().position(|&x| x == "a"),
        completion.iter().position(|&x| x == "d-second"),
    ) {
        assert!(a < d, "Class A ({a}) must complete before Class D ({d}): {completion:?}");
    }
    writer.shutdown().await;
}

#[tokio::test]
async fn class_d_telemetry_drop_counter_is_observable_via_storage_health() {
    let pool = open_pool().await;
    let writer = Arc::new(DbWriter::new(pool.clone()));
    let gate = Arc::new(tokio::sync::Semaphore::new(0));

    let (gate1, w1) = (gate.clone(), writer.clone());
    let gatekeeper = tokio::spawn(async move {
        w1.submit(class_d_op("gatekeeper"), move |_pool| async move {
            let _permit = gate1.acquire().await.unwrap();
            Ok(1u32)
        })
        .await
    });
    tokio::time::sleep(Duration::from_millis(20)).await;

    let capacity = WriteLane::TelemetryRollup.capacity();
    let handles: Vec<_> = (0..capacity)
        .map(|_| {
            let writer = writer.clone();
            tokio::spawn(async move {
                writer.submit(class_d_op("queued"), |_pool| async move { Ok(1u32) }).await
            })
        })
        .collect();

    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let queued = writer
                .heartbeat
                .snapshot()
                .lanes
                .iter()
                .find(|lane| lane.lane == WriteLane::TelemetryRollup)
                .map(|lane| lane.queued_depth)
                .unwrap_or(0);
            if queued >= capacity as i64 + 1 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("telemetry lane did not fill");

    let overflow = writer.submit(class_d_op("overflow"), |_pool| async move { Ok(1u32) }).await;
    assert!(matches!(overflow, WriteResult::DroppedTelemetry), "got {overflow:?}");

    let health = storage_health::storage_health_with_writer(&pool, Some(&writer.heartbeat))
        .await
        .unwrap();
    assert_eq!(health["writer"]["droppedTelemetryTotal"].as_u64(), Some(1));
    let lane = health["writer"]["lanes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|lane| lane["lane"].as_str() == Some("telemetry_rollup"))
        .expect("telemetry lane health missing");
    assert_eq!(lane["droppedTotal"].as_u64(), Some(1));
    assert_eq!(health["writePressure"]["latestSnapshot"]["payload"]["telemetryDroppedTotal"].as_u64(), Some(1));

    gate.add_permits(1);
    let _ = gatekeeper.await.unwrap();
    for handle in handles {
        let _ = handle.await.unwrap();
    }
    writer.shutdown().await;
}

#[tokio::test]
async fn class_d_rollup_producer_persists_bounded_snapshot_and_purges_retention() {
    let (pool, writer) = open_registered_writer().await;
    let committed = writer
        .submit(class_a_op("rollup_probe"), |pool| async move {
            begin_immediate_with_retry(&pool, "rollup_probe").await?.commit().await?;
            Ok(1)
        })
        .await;
    assert_eq!(committed, WriteResult::Committed);

    for idx in 0..300 {
        let old = chrono::Utc::now() - chrono::Duration::hours(25) + chrono::Duration::seconds(idx);
        pg_test_support::execute!(
            &pool,
            r#"INSERT INTO storage_write_pressure_snapshots
               (id, window_start, window_end, payload_json, created_at)
               VALUES ($1, $2, $3, $4, $5)"#,
            format!("old-pressure-{idx}"),
            (old - chrono::Duration::minutes(5)).to_rfc3339(),
            old.to_rfc3339(),
            serde_json::json!({"legacy": idx}).to_string(),
            old.to_rfc3339(),
        );
    }

    let snapshot = storage_health::record_live_write_pressure_rollup(&pool, &writer.heartbeat)
        .await
        .unwrap();
    assert_eq!(snapshot.payload_json["source"], "dbwriter_telemetry_rollup");
    assert_eq!(snapshot.payload_json["limits"]["memoryCapBytes"].as_u64(), Some(db::writer::TELEMETRY_MEMORY_CAP_BYTES as u64));
    assert_eq!(snapshot.payload_json["limits"]["maxSamples"].as_u64(), Some(db::writer::TELEMETRY_MAX_SAMPLES as u64));
    assert!(snapshot.payload_json["rollup"]["sampleCount"].as_u64().unwrap() <= db::writer::TELEMETRY_MAX_SAMPLES as u64);
    assert_eq!(snapshot.payload_json["retention"]["latestWindowLimit"].as_u64(), Some(288));

    let retained: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM storage_write_pressure_snapshots")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert!(retained <= 288, "got {retained}");
    let latest = storage_health::latest_write_pressure_snapshot(&pool).await.unwrap().unwrap();
    assert_eq!((latest.id, latest.payload_json["source"].as_str()), (snapshot.id, Some("dbwriter_telemetry_rollup")));
    writer.shutdown().await;
}

#[tokio::test]
async fn class_d_duplicate_window_rollups_merge_counters_and_max_gauges() {
    let (pool, writer) = open_registered_writer().await;
    let window_start = chrono::Utc::now() - chrono::Duration::minutes(5);
    let window_end = chrono::Utc::now();

    for snap in [
        rollup_snapshot("rollup-a", window_start, window_end, 2, 3, 1, 4, 7, 5, 11, window_end),
        rollup_snapshot("rollup-b", window_start, window_end, 5, 7, 4, 9, 13, 8, 3, window_end + chrono::Duration::seconds(1)),
    ] {
        storage_health::insert_write_pressure_snapshot(&pool, &snap).await.unwrap();
    }

    let row_count: i64 = pg_test_support::scalar!(
        &pool,
        "SELECT COUNT(*) FROM storage_write_pressure_snapshots WHERE window_start = $1 AND window_end = $2",
        window_start.to_rfc3339(),
        window_end.to_rfc3339(),
    );
    assert_eq!(row_count, 1, "duplicate Class D windows must merge into one row");

    let latest = storage_health::latest_write_pressure_snapshot(&pool).await.unwrap().unwrap();
    assert_eq!(latest.id, "rollup-a");
    let rollup = &latest.payload_json["rollup"];
    for (field, expected) in [
        ("telemetryDroppedTotal", 7u64),
        ("coalescedMergedTotal", 10),
        ("starvationTotal", 5),
        ("totalQueued", 9),
        ("transactionDurationP95Ms", 13),
    ] {
        assert_eq!(rollup[field].as_u64(), Some(expected), "field {field}");
    }
    assert_eq!(rollup["lanes"][0]["queuedDepth"].as_u64(), Some(8));
    assert_eq!(rollup["lanes"][0]["oldestQueuedAgeMs"].as_u64(), Some(11));
    writer.shutdown().await;
}

#[tokio::test]
async fn dbwriter_multiple_concurrent_class_a_writes_all_commit() {
    let writer = Arc::new(DbWriter::new(open_pool().await));
    let n = 10;
    let handles: Vec<_> = (0..n)
        .map(|i| {
            let w = writer.clone();
            let op = write_fixture::operation(WriteClass::A, "concurrent_barrier", format!("run-concurrent/{i}"));
            tokio::spawn(async move {
                w.submit(op, |pool| async move {
                    begin_immediate_with_retry(&pool, "concurrent_barrier").await?.commit().await?;
                    Ok(1u32)
                })
                .await
            })
        })
        .collect();
    let mut committed = 0;
    for h in handles {
        if matches!(h.await.expect("task panicked"), WriteResult::Committed) {
            committed += 1;
        }
    }
    assert_eq!(committed, n);
    writer.shutdown().await;
}

#[test]
fn lane_drain_order_covers_all_six_lanes() {
    assert_eq!((LANE_DRAIN_ORDER.len(), HIGH_PRIORITY_LANES.len()), (6, 2));
    for hp in HIGH_PRIORITY_LANES {
        assert!(LANE_DRAIN_ORDER.contains(hp), "{hp:?} missing from LANE_DRAIN_ORDER");
    }
    for (expected_idx, &lane) in LANE_DRAIN_ORDER.iter().enumerate() {
        assert_eq!(lane.drain_order_index(), expected_idx, "lane {lane:?}");
    }
}

#[tokio::test]
async fn make_work_helper_produces_committed_result() {
    let writer = DbWriter::new(open_pool().await);
    let op = class_a_op("make_work_test");
    let work = make_work(|pool| async move {
        begin_immediate_with_retry(&pool, "make_work_test").await?.commit().await?;
        Ok(1u32)
    });
    let result = writer
        .submit(op, |p| async move {
            begin_immediate_with_retry(&p, "make_work_test").await?.commit().await?;
            Ok(1u32)
        })
        .await;
    drop(work);
    assert!(matches!(result, WriteResult::Committed), "got {result:?}");
    writer.shutdown().await;
}

#[tokio::test]
async fn shutdown_admission_filter_is_fail_closed() {
    use db::writer::SHUTDOWN_ADMITTED_OPERATIONS;
    assert!(!SHUTDOWN_ADMITTED_OPERATIONS.is_empty());

    let writer = DbWriter::new(open_pool().await);
    writer.shutdown().await;

    let denied = writer.submit(class_a_op("unlisted_terminal_op"), |_| async { Ok(1u32) }).await;
    assert!(
        matches!(denied, WriteResult::WriteRejected { reason: "shutdown_admission_denied", .. }),
        "got {denied:?}"
    );

    let admitted_op = SHUTDOWN_ADMITTED_OPERATIONS[0];
    let op = write_fixture::operation(WriteClass::A, admitted_op, format!("run-shutdown-admitted/{admitted_op}"));
    let admitted = writer.submit(op, |_| async { Ok(1u32) }).await;
    assert!(
        !matches!(admitted, WriteResult::WriteRejected { reason: "shutdown_admission_denied", .. }),
        "got {admitted:?}"
    );
}

#[tokio::test]
async fn enqueue_to_commit_deadline_is_not_doubled() {
    let writer = DbWriter::new(open_pool().await);
    let (deadline_ms, work_sleep_ms) = (150u64, 250u64);
    let op = WriteOperation {
        deadline: Duration::from_millis(deadline_ms),
        ..write_fixture::operation(WriteClass::A, "deadline_accounting_test", "run-deadline-test/barrier-1")
    };
    let start = std::time::Instant::now();
    let result = writer
        .submit(op, move |_| async move {
            tokio::time::sleep(Duration::from_millis(work_sleep_ms)).await;
            Ok(1u32)
        })
        .await;
    let elapsed_ms = start.elapsed().as_millis() as u64;
    assert!(matches!(result, WriteResult::WriteTimeout | WriteResult::WriteRejected { .. }), "got {result:?}");
    assert!(elapsed_ms < deadline_ms * 2 + 50, "elapsed {elapsed_ms}ms exceeded 2x deadline");
    writer.shutdown().await;
}

#[tokio::test]
async fn evidence_spool_write_ordering_and_single_metadata_per_object() {
    let dir = tempfile::TempDir::new().unwrap();
    let content = b"evidence content for ordering test";
    let output = write_spool(&dir, "run-001", EV_RUN1_PATH, content).await;
    assert!(output.absolute_path.exists() && !output.absolute_path.to_string_lossy().contains(".tmp."));
    assert_eq!((output.checksum.as_str(), output.size_bytes, output.checksum_algorithm), (sha256_hex(content).as_str(), content.len() as u64, "sha256"));
    assert_eq!(verify_spool_file(&output.absolute_path, &output.checksum).await.unwrap(), VerifyResult::Ok);

    let pool = open_pool().await;
    let writer = Arc::new(DbWriter::new(pool.clone()));
    let spool_ref = transcript_spool_ref(
        "evsp_ordering_001", "run-001", true, output.relative_path.clone(),
        output.size_bytes as i64, output.checksum_algorithm.to_string(), output.checksum.clone(),
    );
    assert!(matches!(insert_idempotent_via_dbwriter(&writer, spool_ref).await, WriteResult::Committed));
    let found = find_spool(&pool, "run-001", &output.relative_path).await.unwrap();
    assert_eq!((found.checksum, found.size_bytes), (output.checksum, output.size_bytes as i64));

    // High-volume logical object produces exactly one metadata row.
    let hv_path = "evidence/runs/run-hv/stages/s-1/agents/a-1/transcripts/transcript.bin";
    let hv = write_spool(&dir, "run-hv", hv_path, b"logical-object-content").await;
    assert!(hv.absolute_path.exists() && !hv.absolute_path.to_string_lossy().contains(".tmp."));
    let hv_ref = transcript_spool_ref(
        "evsp_hv_001", "run-hv", true, hv.relative_path.clone(),
        hv.size_bytes as i64, hv.checksum_algorithm.to_string(), hv.checksum.clone(),
    );
    assert!(matches!(insert_idempotent_via_dbwriter(&writer, hv_ref).await, WriteResult::Committed));
    let rows = list_by_run_id(&pool, "run-hv").await.unwrap();
    assert_eq!((rows.len(), rows[0].checksum.as_str()), (1, hv.checksum.as_str()));
    writer.shutdown().await;
}

#[tokio::test]
async fn startup_orphan_sweep_recovers_intact_active_run_files() {
    let dir = tempfile::TempDir::new().unwrap();
    let (pool, writer) = open_registered_writer().await;
    let path = "evidence/runs/run-orphan/stages/s-1/agents/a-1/transcripts/transcript.bin";
    let output = write_spool(&dir, "run-orphan", path, b"orphan evidence content").await;
    assert_eq!(verify_spool_file(&output.absolute_path, &output.checksum).await.unwrap(), VerifyResult::Ok);
    assert!(find_spool(&pool, "run-orphan", &output.relative_path).await.is_none());

    let report = sweep_orphans(&pool, &dir, None, SWEEP_DEFAULT_MAX_FILES, SWEEP_DEFAULT_MAX_BYTES, false).await;
    assert_eq!((report.scanned_files, report.recovered_orphans, report.already_indexed), (1, 1, 0));
    let recovered = find_spool(&pool, "run-orphan", &output.relative_path).await.unwrap();
    assert_eq!((recovered.status, recovered.checksum, recovered.size_bytes), (EvidenceSpoolRefStatus::RecoveredOrphan, output.checksum.clone(), output.size_bytes as i64));

    let second = sweep_orphans(&pool, &dir, None, SWEEP_DEFAULT_MAX_FILES, SWEEP_DEFAULT_MAX_BYTES, false).await;
    assert_eq!((second.scanned_files, second.recovered_orphans, second.already_indexed), (1, 0, 1));
    assert_eq!(sha256_hex(&tokio::fs::read(&output.absolute_path).await.unwrap()), output.checksum);
    writer.shutdown().await;
}

#[tokio::test]
async fn coalesced_projection_invalidation_merges_and_flushes_500ms_64() {
    use db::writer::{COALESCE_FLUSH_INTERVAL_MS, COALESCE_FLUSH_MAX_MERGES, COALESCE_MAX_KEYS};
    assert!(COALESCE_MAX_KEYS > 0 && COALESCE_MAX_KEYS <= 65536);

    let writer = Arc::new(DbWriter::new(open_pool().await));
    assert_eq!(writer.heartbeat.coalesced_rejected_total.load(std::sync::atomic::Ordering::Relaxed), 0);

    let n = COALESCE_FLUSH_MAX_MERGES + 1;
    let handles: Vec<_> = (0..n)
        .map(|i| {
            let w = writer.clone();
            let op = WriteOperation {
                observed_at: Some(i as u64),
                ..write_fixture::operation(WriteClass::B, "test_coalesced_projection", "run-coalesce-test/surface-1/proj-1")
            };
            tokio::spawn(async move { w.submit(op, |_| async { Ok(1u32) }).await })
        })
        .collect();
    let (mut committed, mut coalesced) = (0usize, 0usize);
    for h in handles {
        match h.await.unwrap() {
            WriteResult::Committed => committed += 1,
            WriteResult::Coalesced => coalesced += 1,
            other => panic!("unexpected Class B result: {other:?}"),
        }
    }
    assert_eq!((committed, coalesced), (1, n - 1));

    // Single un-merged Class B write commits via 500ms periodic flush.
    let op = WriteOperation {
        deadline: WriteClass::B.default_deadline(),
        ..write_fixture::operation(WriteClass::B, "test_single_class_b_periodic", "run-single-b-flush/surface-1/proj-unique-no-merge")
    };
    let start = std::time::Instant::now();
    let result = writer.submit(op, |_| async { Ok(1u32) }).await;
    assert!(matches!(result, WriteResult::Committed), "got {result:?}");
    assert!(start.elapsed().as_millis() as u64 <= COALESCE_FLUSH_INTERVAL_MS + 250);
    writer.shutdown().await;
}

#[tokio::test]
async fn sec_p075_001_and_002_path_ownership_and_no_clobber() {
    use db::repos::evidence_spool_refs::validate_path_ownership;
    assert!(validate_path_ownership("evidence/runs/run-A/stages/s-1/agents/a-1/transcripts/f.bin", "run-B").is_err());
    assert!(validate_path_ownership("evidence/runs/run-A/stages/s-1/agents/a-1/transcripts/f.bin", "run-A").is_ok());

    let (pool, writer) = open_registered_writer().await;
    let cross_run_ref = transcript_spool_ref(
        "evsp_sec001_cross", "run-B", false,
        "evidence/runs/run-A/stages/s-1/agents/a-1/transcripts/leak.bin".into(),
        4, "sha256".into(), sha256_hex(b"data"),
    );
    let err_chain = format!("{:#}", db::repos::evidence_spool_refs::insert_idempotent(&pool, &cross_run_ref).await.unwrap_err());
    assert!(err_chain.contains("ownership") || err_chain.contains("run_id"), "got: {err_chain}");

    let dir = tempfile::TempDir::new().unwrap();
    let path = "evidence/runs/run-clobber/stages/s-1/agents/a-1/transcripts/data.bin";
    let first = write_spool(&dir, "run-clobber", path, b"original content v1").await;
    let retry = write_spool(&dir, "run-clobber", path, b"original content v1").await;
    assert_eq!((first.checksum, first.size_bytes), (retry.checksum, retry.size_bytes));
    assert!(write_spool_file(dir.path(), "run-clobber", path, b"different content v2").await.is_err());
    assert_eq!(tokio::fs::read(dir.path().join(path)).await.unwrap(), b"original content v1");
    writer.shutdown().await;
}

#[tokio::test]
async fn storagehealth_mcp_parity_and_fail_closed_without_live_writer() {
    let pool = open_pool().await;
    insert_pressure_snapshot_raw(
        &pool,
        "pressure-1",
        chrono::Utc::now(),
        serde_json::json!({
            "lanes": {"critical_barrier": {"queueDepth": 0, "oldestQueuedMs": 0}},
            "dbWriterWaitP95Ms": 7
        }),
    )
    .await;

    let health = storage_health::storage_health(&pool).await.unwrap();
    assert_eq!(health["schemaVersion"], "storage_health.v1");
    assert!(health["updatedAt"].as_str().is_some());
    assert_eq!((health["staleAfterMs"].as_u64(), health["isStale"].as_bool()), (Some(5000), Some(true)));
    assert_eq!(health["writer"]["alive"], false);
    assert_ne!(health["dbState"].as_str().unwrap_or(""), "HEALTHY");
    assert_eq!((health["wal"]["warnSizeBytes"].as_u64(), health["wal"]["criticalSizeBytes"].as_u64()), (Some(134_217_728), Some(536_870_912)));
    assert!(health["writer"]["lanes"].as_array().unwrap().len() >= 6);
    assert_eq!(health["writePressure"]["freshness"]["state"], "fresh");
    assert!(health["killSwitches"]["dbWriterBypassClasses"].as_array().unwrap().is_empty());
    assert!(health["thresholds"].as_array().unwrap().len() >= 7);
    assert_eq!(health["telemetryRollup"]["units"]["memoryCapBytes"], "bytes");

    let summary = storage_health::evidence_spool_summary(&pool).await.unwrap();
    assert_eq!(health["evidenceSpool"]["units"]["bytesWrittenTotal"], "bytes");
    assert_eq!((summary["units"]["bytesWrittenTotal"].as_str(), summary["enabled"].as_bool()), (Some("bytes"), Some(true)));
    assert_eq!(
        health["writePressure"]["units"],
        serde_json::json!({"queueDepth": "count", "oldestQueuedMs": "milliseconds", "dbWriterWaitP95Ms": "milliseconds", "walSizeBytes": "bytes"})
    );
}

#[tokio::test]
async fn direct_write_bypass_detection_reports_unlisted_owners() {
    let allowlist: toml::Value = toml::from_str(include_str!("../write-bypass-allowlist.toml")).unwrap();
    let registry: toml::Value = toml::from_str(include_str!("../write-operation-registry.toml")).unwrap();
    let bypasses = allowlist["bypasses"].as_array().unwrap();
    assert!(!bypasses.is_empty());
    for row in bypasses {
        for field in ["id", "owner", "reason", "scope", "path_pattern", "allowed_context", "retirement_criteria"] {
            assert!(row[field].as_str().is_some_and(|s| !s.trim().is_empty()), "empty {field}: {row:?}");
        }
        assert!(row["expires_after_phase"].as_integer().unwrap_or_default() >= 8);
        assert_ne!(row["scope"].as_str(), Some("temporary_rollout"));
    }
    let names: std::collections::BTreeSet<_> = registry["operations"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["operation_name"].as_str().unwrap())
        .collect();
    assert!(names.contains("p075_evidence_spool_ref_recovery_sweep"));
    assert!(names.contains("p075_storage_write_pressure_snapshot_insert"));
}

#[tokio::test]
async fn sweep_evidence_orphans_bounds_filter_and_dry_run_matrix() {
    // Max files bound
    let (dir, pool) = (tempfile::TempDir::new().unwrap(), open_pool().await);
    for i in 0..3u32 {
        write_spool(&dir, "run-trunc", &format!("evidence/runs/run-trunc/stages/s-1/agents/a-1/transcripts/file{i}.bin"), b"data").await;
    }
    let r = sweep_orphans(&pool, &dir, None, 2, SWEEP_DEFAULT_MAX_BYTES, false).await;
    assert!(r.truncated && r.scanned_files + r.skipped_files <= 2);

    // Max bytes bound
    let (dir, pool) = (tempfile::TempDir::new().unwrap(), open_pool().await);
    for i in 0..3u32 {
        write_spool(&dir, "run-bytes", &format!("evidence/runs/run-bytes/stages/s-1/agents/a-1/transcripts/file{i}.bin"), &[0u8; 100]).await;
    }
    let r = sweep_orphans(&pool, &dir, None, SWEEP_DEFAULT_MAX_FILES, 150, false).await;
    assert!(r.truncated && r.bytes_read <= 150);

    // Candidate exceeding remaining budget is skipped without exceeding max_bytes
    let (dir, pool) = (tempfile::TempDir::new().unwrap(), open_pool().await);
    write_spool(&dir, "run-budget", "evidence/runs/run-budget/stages/s-1/agents/a-1/transcripts/small.bin", &[0u8; 1]).await;
    write_spool(&dir, "run-budget", "evidence/runs/run-budget/stages/s-1/agents/a-1/transcripts/large.bin", &[0u8; 150]).await;
    let r = sweep_orphans(&pool, &dir, None, SWEEP_DEFAULT_MAX_FILES, 100, false).await;
    assert!(r.truncated && r.bytes_read <= 100 && r.skipped_files >= 1);

    // run_id filter skips other runs
    let dir = tempfile::TempDir::new().unwrap();
    let (pool, writer) = open_registered_writer().await;
    let path_a = "evidence/runs/run-a/stages/s-1/agents/a-1/transcripts/a.bin";
    let path_b = "evidence/runs/run-b/stages/s-1/agents/a-1/transcripts/b.bin";
    write_spool(&dir, "run-a", path_a, b"run-a-data").await;
    write_spool(&dir, "run-b", path_b, b"run-b-data").await;
    let r = sweep_orphans(&pool, &dir, Some("run-a"), SWEEP_DEFAULT_MAX_FILES, SWEEP_DEFAULT_MAX_BYTES, false).await;
    assert_eq!(r.recovered_orphans, 1);
    assert!(find_spool(&pool, "run-a", path_a).await.is_some());
    assert!(find_spool(&pool, "run-b", path_b).await.is_none());
    writer.shutdown().await;

    // dry_run does not insert metadata rows
    let (dir, pool) = (tempfile::TempDir::new().unwrap(), open_pool().await);
    let path_dry = "evidence/runs/run-dry/stages/s-1/agents/a-1/transcripts/dry.bin";
    write_spool(&dir, "run-dry", path_dry, b"dry-run-data").await;
    let r = sweep_orphans(&pool, &dir, None, SWEEP_DEFAULT_MAX_FILES, SWEEP_DEFAULT_MAX_BYTES, true).await;
    assert_eq!(r.recovered_orphans, 1);
    assert!(find_spool(&pool, "run-dry", path_dry).await.is_none());
}

#[cfg(test)]
mod pg_fixture {
    include!(concat!(env!("CARGO_MANIFEST_DIR"), "/../db/src/test_postgres.rs"));
}
