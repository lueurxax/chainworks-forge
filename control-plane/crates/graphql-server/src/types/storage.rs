use async_graphql::*;

/// P075 storage database state classification.
#[derive(Enum, Copy, Clone, Eq, PartialEq, Debug)]
#[graphql(name = "StorageDbState")]
pub enum GqlStorageDbState {
    #[graphql(name = "HEALTHY")]
    Healthy,
    #[graphql(name = "DEGRADED")]
    Degraded,
    #[graphql(name = "STALE")]
    Stale,
    #[graphql(name = "MIGRATION_EMPTY")]
    MigrationEmpty,
    #[graphql(name = "LEGACY_ABSENT")]
    LegacyAbsent,
}

/// P075 DbWriter write class (priority lane classification).
#[derive(Enum, Copy, Clone, Eq, PartialEq, Debug)]
#[graphql(name = "WriteClass")]
pub enum GqlWriteClass {
    #[graphql(name = "A")]
    A,
    #[graphql(name = "B")]
    B,
    #[graphql(name = "C")]
    C,
    #[graphql(name = "D")]
    D,
}

/// P075 evidence spool file kind.
#[derive(Enum, Copy, Clone, Eq, PartialEq, Debug)]
#[graphql(name = "EvidenceKind")]
pub enum GqlEvidenceKind {
    #[graphql(name = "TRANSCRIPT")]
    Transcript,
    #[graphql(name = "TOOL_TRACE")]
    ToolTrace,
    #[graphql(name = "STDOUT")]
    Stdout,
    #[graphql(name = "STDERR")]
    Stderr,
    #[graphql(name = "RECEIPT")]
    Receipt,
    #[graphql(name = "RUNTIME_EVENT")]
    RuntimeEvent,
    #[graphql(name = "MODEL_DELTA")]
    ModelDelta,
    #[graphql(name = "DELIVERY_READBACK")]
    DeliveryReadback,
}

#[derive(SimpleObject, Debug, Clone)]
#[graphql(name = "StorageHealthThreshold", rename_fields = "camelCase")]
pub struct GqlStorageHealthThreshold {
    pub metric: String,
    pub warn: f64,
    pub critical: f64,
    pub unit: String,
    pub action: String,
}

#[derive(SimpleObject, Debug, Clone)]
#[graphql(name = "DbWriterLaneHealth", rename_fields = "camelCase")]
pub struct GqlDbWriterLaneHealth {
    pub lane: String,
    pub capacity: i64,
    pub queued_depth: i64,
    pub queued_depth_ratio: f64,
    pub oldest_queued_age_ms: Option<i64>,
    pub rejected_total: i64,
    pub dropped_total: i64,
}

#[derive(SimpleObject, Debug, Clone)]
#[graphql(name = "DbWriterHealth", rename_fields = "camelCase")]
pub struct GqlDbWriterHealth {
    pub alive: bool,
    pub last_heartbeat_at: Option<String>,
    pub last_drain_at: Option<String>,
    pub total_queued: i64,
    pub lanes: Vec<GqlDbWriterLaneHealth>,
    pub write_lock_wait_p50_ms: Option<f64>,
    pub write_lock_wait_p95_ms: Option<f64>,
    pub transaction_duration_p50_ms: Option<f64>,
    pub transaction_duration_p95_ms: Option<f64>,
    pub busy_retry_rate_per_minute: f64,
    pub busy_retry_exhausted_total: i64,
    pub rejected_total: i64,
    pub dropped_telemetry_total: i64,
}

#[derive(SimpleObject, Debug, Clone)]
#[graphql(name = "WalHealth", rename_fields = "camelCase")]
pub struct GqlWalHealth {
    pub available: bool,
    pub unavailable_reason: Option<String>,
    pub size_bytes: Option<i64>,
    pub warn_size_bytes: i64,
    pub critical_size_bytes: i64,
    pub last_checkpoint_at: Option<String>,
    pub checkpoint_duration_p95_ms: Option<f64>,
}

#[derive(SimpleObject, Debug, Clone)]
#[graphql(name = "ProjectionStorageHealth", rename_fields = "camelCase")]
pub struct GqlProjectionStorageHealth {
    pub pending_invalidations: i64,
    pub projection_lag_ms: Option<i64>,
    pub latency_ms: Option<i64>,
    pub rebuild_duration_p95_ms: Option<f64>,
    pub coalesced_keys_pending: i64,
    pub coalesced_merged_total: i64,
    pub coalesced_flush_age_p95_ms: Option<f64>,
}

#[derive(SimpleObject, Debug, Clone)]
#[graphql(name = "ProjectionFreshnessV1", rename_fields = "camelCase")]
pub struct GqlProjectionFreshnessV1 {
    pub projection_name: String,
    pub source_name: Option<String>,
    pub watermark_ms: i64,
    pub is_poisoned: bool,
    pub last_error: Option<String>,
    pub updated_at_ms: i64,
    pub throttled_until_ms: Option<i64>,
    pub backlog_rows: i64,
    pub backlog_bytes: i64,
}

#[derive(Enum, Copy, Clone, Eq, PartialEq, Debug)]
#[graphql(name = "CircuitStatusV1")]
pub enum GqlCircuitStatusV1 {
    #[graphql(name = "CLOSED")]
    Closed,
    #[graphql(name = "OPEN")]
    Open,
    #[graphql(name = "HALF_OPEN")]
    HalfOpen,
}

#[derive(SimpleObject, Debug, Clone)]
#[graphql(name = "HotReadCircuitStateV1", rename_fields = "camelCase")]
pub struct GqlHotReadCircuitStateV1 {
    pub governed_surface: String,
    pub circuit_status: GqlCircuitStatusV1,
    pub consecutive_successes: i32,
    pub consecutive_failures: i32,
    pub last_violation_kind: Option<String>,
    pub would_open: bool,
    pub last_opened_at_ms: Option<i64>,
    pub retry_after_ms: Option<i64>,
    pub updated_at_ms: i64,
    pub latency_ms: Option<i64>,
}

#[derive(SimpleObject, Debug, Clone)]
#[graphql(name = "MaintenanceOperationStatusV1", rename_fields = "camelCase")]
pub struct GqlMaintenanceOperationStatusV1 {
    pub id: String,
    pub operation_kind: String,
    pub status: String,
    pub idempotency_key: String,
    pub slot_generation: i64,
    pub started_at_ms: Option<i64>,
    pub completed_at_ms: Option<i64>,
    pub error: Option<String>,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
}

#[derive(SimpleObject, Debug, Clone)]
#[graphql(name = "DegradedStateV1", rename_fields = "camelCase")]
pub struct GqlDegradedStateV1 {
    pub severity: String,
    pub reason: String,
    pub message: String,
}

#[derive(SimpleObject, Debug, Clone)]
#[graphql(name = "EvidenceSpoolSummary", rename_fields = "camelCase")]
pub struct GqlEvidenceSpoolSummary {
    pub enabled: bool,
    pub files_written_total: i64,
    pub bytes_written_total: i64,
    pub metadata_rows_total: i64,
    pub orphan_files: i64,
    pub orphan_bytes: i64,
    pub recovered_files: i64,
    pub checksum_mismatch_files: i64,
    pub pending_delete_files: i64,
}

#[derive(SimpleObject, Debug, Clone)]
#[graphql(name = "StorageKillSwitchState", rename_fields = "camelCase")]
pub struct GqlStorageKillSwitchState {
    pub db_writer_bypass_classes: Vec<GqlWriteClass>,
    pub coalescing_disabled_keys: Vec<String>,
    pub evidence_spool_disabled_kinds: Vec<GqlEvidenceKind>,
}

#[derive(SimpleObject, Debug, Clone)]
#[graphql(name = "StorageHealth", rename_fields = "camelCase", complex)]
pub struct GqlStorageHealth {
    pub updated_at: String,
    pub stale_after_ms: i64,
    pub is_stale: bool,
    pub db_state: GqlStorageDbState,
    pub writer: GqlDbWriterHealth,
    pub wal: GqlWalHealth,
    #[graphql(skip)]
    pub projections: GqlProjectionStorageHealth,
    pub evidence_spool: GqlEvidenceSpoolSummary,
    pub kill_switches: GqlStorageKillSwitchState,
    pub thresholds: Vec<GqlStorageHealthThreshold>,
    pub projection_freshness: Vec<GqlProjectionFreshnessV1>,
    pub hot_read_guards: Vec<GqlHotReadCircuitStateV1>,
    pub maintenance_operations: Vec<GqlMaintenanceOperationStatusV1>,
    pub degraded: Option<GqlDegradedStateV1>,
    pub rollout: serde_json::Value,
}

#[ComplexObject]
impl GqlStorageHealth {
    async fn projections(&self) -> GqlProjectionStorageHealth {
        db::metrics::increment_counter("storage_health_legacy_projection_field_compat_total");
        self.projections.clone()
    }

    async fn projection_freshness_by_source(
        &self,
        #[graphql(default)] projection_name: Option<String>,
        #[graphql(default)] source_name: Option<String>,
    ) -> Vec<GqlProjectionFreshnessV1> {
        self.projection_freshness
            .iter()
            .filter(|f| {
                let name_match = projection_name
                    .as_ref()
                    .map_or(true, |p| &f.projection_name == p);
                let source_match = source_name
                    .as_ref()
                    .map_or(true, |s| f.source_name.as_ref() == Some(s));
                name_match && source_match
            })
            .cloned()
            .collect()
    }
}

impl GqlStorageHealth {
    /// Build from the JSON produced by `db::repos::storage_health::storage_health()`.
    pub fn from_storage_health_json(json: serde_json::Value) -> anyhow::Result<Self> {
        let j_str = |v: &serde_json::Value, k: &str, d: &str| v[k].as_str().unwrap_or(d).to_string();
        let j_ostr = |v: &serde_json::Value, k: &str| v[k].as_str().map(String::from);
        let j_i64 = |v: &serde_json::Value, k: &str, d: i64| v[k].as_i64().unwrap_or(d);
        let j_f64 = |v: &serde_json::Value, k: &str, d: f64| v[k].as_f64().unwrap_or(d);
        let j_bool = |v: &serde_json::Value, k: &str, d: bool| v[k].as_bool().unwrap_or(d);
        fn map_arr<T>(v: &serde_json::Value, f: impl Fn(&serde_json::Value) -> Option<T>) -> Vec<T> {
            v.as_array().map(|a| a.iter().filter_map(f).collect()).unwrap_or_default()
        }

        // Fail-closed: absent or unrecognised dbState is DEGRADED, not HEALTHY (SEC-005).
        let db_state = match json["dbState"].as_str().unwrap_or("DEGRADED") {
            "HEALTHY" => GqlStorageDbState::Healthy,
            "STALE" => GqlStorageDbState::Stale,
            "MIGRATION_EMPTY" => GqlStorageDbState::MigrationEmpty,
            "LEGACY_ABSENT" => GqlStorageDbState::LegacyAbsent,
            _ => GqlStorageDbState::Degraded,
        };

        let w = &json["writer"];
        let lanes = map_arr(&w["lanes"], |l| Some(GqlDbWriterLaneHealth {
            lane: j_str(l, "lane", ""), capacity: j_i64(l, "capacity", 0),
            queued_depth: j_i64(l, "queuedDepth", 0), queued_depth_ratio: j_f64(l, "queuedDepthRatio", 0.0),
            oldest_queued_age_ms: l["oldestQueuedAgeMs"].as_i64(),
            rejected_total: j_i64(l, "rejectedTotal", 0), dropped_total: j_i64(l, "droppedTotal", 0),
        }));
        // Fail-closed: absent writer.alive is false, not true (SEC-005).
        let writer = GqlDbWriterHealth {
            alive: j_bool(w, "alive", false), last_heartbeat_at: j_ostr(w, "lastHeartbeatAt"),
            last_drain_at: j_ostr(w, "lastDrainAt"), total_queued: j_i64(w, "totalQueued", 0), lanes,
            write_lock_wait_p50_ms: w["writeLockWaitP50Ms"].as_f64(),
            write_lock_wait_p95_ms: w["writeLockWaitP95Ms"].as_f64(),
            transaction_duration_p50_ms: w["transactionDurationP50Ms"].as_f64(),
            transaction_duration_p95_ms: w["transactionDurationP95Ms"].as_f64(),
            busy_retry_rate_per_minute: j_f64(w, "busyRetryRatePerMinute", 0.0),
            busy_retry_exhausted_total: j_i64(w, "busyRetryExhaustedTotal", 0),
            rejected_total: j_i64(w, "rejectedTotal", 0),
            dropped_telemetry_total: j_i64(w, "droppedTelemetryTotal", 0),
        };
        let wal_json = &json["wal"];
        let wal = GqlWalHealth {
            available: j_bool(wal_json, "available", false), unavailable_reason: j_ostr(wal_json, "unavailableReason"),
            size_bytes: wal_json["sizeBytes"].as_i64(),
            warn_size_bytes: j_i64(wal_json, "warnSizeBytes", 134_217_728),
            critical_size_bytes: j_i64(wal_json, "criticalSizeBytes", 536_870_912),
            last_checkpoint_at: j_ostr(wal_json, "lastCheckpointAt"),
            checkpoint_duration_p95_ms: wal_json["checkpointDurationP95Ms"].as_f64(),
        };
        let proj = &json["projections"];
        let projections = GqlProjectionStorageHealth {
            pending_invalidations: j_i64(proj, "pendingInvalidations", 0),
            projection_lag_ms: proj["projectionLagMs"].as_i64(), latency_ms: proj["latencyMs"].as_i64(),
            rebuild_duration_p95_ms: proj["rebuildDurationP95Ms"].as_f64(),
            coalesced_keys_pending: j_i64(proj, "coalescedKeysPending", 0),
            coalesced_merged_total: j_i64(proj, "coalescedMergedTotal", 0),
            coalesced_flush_age_p95_ms: proj["coalescedFlushAgeP95Ms"].as_f64(),
        };
        let projection_freshness = map_arr(&json["projectionFreshness"], |f| Some(GqlProjectionFreshnessV1 {
            projection_name: j_str(f, "projectionName", ""), source_name: j_ostr(f, "sourceName"),
            watermark_ms: j_i64(f, "watermarkMs", 0), is_poisoned: j_bool(f, "isPoisoned", false),
            last_error: j_ostr(f, "lastError"), updated_at_ms: j_i64(f, "updatedAtMs", 0),
            throttled_until_ms: f["throttledUntilMs"].as_i64(),
            backlog_rows: j_i64(f, "backlogRows", 0), backlog_bytes: j_i64(f, "backlogBytes", 0),
        }));
        let hot_read_guards = map_arr(&json["hotReadGuards"], |g| Some(GqlHotReadCircuitStateV1 {
            governed_surface: j_str(g, "governedSurface", ""),
            circuit_status: match g["circuitStatus"].as_str().unwrap_or("CLOSED") {
                "OPEN" | "open" => GqlCircuitStatusV1::Open,
                "HALF_OPEN" | "half_open" => GqlCircuitStatusV1::HalfOpen,
                _ => GqlCircuitStatusV1::Closed,
            },
            consecutive_successes: j_i64(g, "consecutiveSuccesses", 0) as i32,
            consecutive_failures: j_i64(g, "consecutiveFailures", 0) as i32,
            last_violation_kind: j_ostr(g, "lastViolationKind"), would_open: j_bool(g, "wouldOpen", false),
            last_opened_at_ms: g["lastOpenedAtMs"].as_i64(), retry_after_ms: g["retryAfterMs"].as_i64(),
            updated_at_ms: j_i64(g, "updatedAtMs", 0), latency_ms: g["latencyMs"].as_i64(),
        }));
        let maintenance_operations = map_arr(&json["maintenanceOperations"], |o| Some(GqlMaintenanceOperationStatusV1 {
            id: j_str(o, "id", ""), operation_kind: j_str(o, "operationKind", ""),
            status: j_str(o, "status", ""), idempotency_key: j_str(o, "idempotencyKey", ""),
            slot_generation: j_i64(o, "slotGeneration", 1),
            started_at_ms: o["startedAtMs"].as_i64(), completed_at_ms: o["completedAtMs"].as_i64(),
            error: j_ostr(o, "error"),
            created_at_ms: j_i64(o, "createdAtMs", 0), updated_at_ms: j_i64(o, "updatedAtMs", 0),
        }));
        let degraded = json["degraded"].as_object().map(|_| {
            let d = &json["degraded"];
            GqlDegradedStateV1 {
                severity: j_str(d, "severity", "info"), reason: j_str(d, "reason", ""), message: j_str(d, "message", ""),
            }
        });
        let rollout = json["rollout"].clone();
        let ev = &json["evidenceSpool"];
        // Fail-closed: absent evidenceSpool.enabled is false, not true (SEC-005).
        let evidence_spool = GqlEvidenceSpoolSummary {
            enabled: j_bool(ev, "enabled", false),
            files_written_total: j_i64(ev, "filesWrittenTotal", 0), bytes_written_total: j_i64(ev, "bytesWrittenTotal", 0),
            metadata_rows_total: j_i64(ev, "metadataRowsTotal", 0), orphan_files: j_i64(ev, "orphanFiles", 0),
            orphan_bytes: j_i64(ev, "orphanBytes", 0), recovered_files: j_i64(ev, "recoveredFiles", 0),
            checksum_mismatch_files: j_i64(ev, "checksumMismatchFiles", 0),
            pending_delete_files: j_i64(ev, "pendingDeleteFiles", 0),
        };
        let ks = &json["killSwitches"];
        let kill_switches = GqlStorageKillSwitchState {
            db_writer_bypass_classes: map_arr(&ks["dbWriterBypassClasses"], |v| match v.as_str()? {
                "A" => Some(GqlWriteClass::A), "B" => Some(GqlWriteClass::B),
                "C" => Some(GqlWriteClass::C), "D" => Some(GqlWriteClass::D), _ => None,
            }),
            coalescing_disabled_keys: map_arr(&ks["coalescingDisabledKeys"], |v| v.as_str().map(String::from)),
            evidence_spool_disabled_kinds: map_arr(&ks["evidenceSpoolDisabledKinds"], |v| match v.as_str()? {
                "TRANSCRIPT" => Some(GqlEvidenceKind::Transcript), "TOOL_TRACE" => Some(GqlEvidenceKind::ToolTrace),
                "STDOUT" => Some(GqlEvidenceKind::Stdout), "STDERR" => Some(GqlEvidenceKind::Stderr),
                "RECEIPT" => Some(GqlEvidenceKind::Receipt), "RUNTIME_EVENT" => Some(GqlEvidenceKind::RuntimeEvent),
                "MODEL_DELTA" => Some(GqlEvidenceKind::ModelDelta),
                "DELIVERY_READBACK" => Some(GqlEvidenceKind::DeliveryReadback), _ => None,
            }),
        };
        let thresholds = map_arr(&json["thresholds"], |t| Some(GqlStorageHealthThreshold {
            metric: t["metric"].as_str()?.to_string(), warn: t["warn"].as_f64()?,
            critical: t["critical"].as_f64()?, unit: t["unit"].as_str()?.to_string(),
            action: t["action"].as_str()?.to_string(),
        }));
        Ok(GqlStorageHealth {
            updated_at: j_str(&json, "updatedAt", ""), stale_after_ms: j_i64(&json, "staleAfterMs", 5000),
            is_stale: j_bool(&json, "isStale", true), db_state, writer, wal, projections,
            evidence_spool, kill_switches, thresholds, projection_freshness, hot_read_guards,
            maintenance_operations, degraded, rollout,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn minimal_health_json(is_stale: serde_json::Value) -> serde_json::Value {
        json!({
            "schemaVersion": "storage_health.v1", "updatedAt": "2026-01-01T00:00:00Z",
            "staleAfterMs": 5000, "isStale": is_stale, "dbState": "DEGRADED",
            "writer": { "alive": false, "totalQueued": 0, "lanes": [],
                "busyRetryRatePerMinute": 0.0, "busyRetryExhaustedTotal": 0,
                "rejectedTotal": 0, "droppedTelemetryTotal": 0 },
            "wal": { "available": false, "warnSizeBytes": 134217728, "criticalSizeBytes": 536870912 },
            "projections": { "pendingInvalidations": 0, "coalescedKeysPending": 0, "coalescedMergedTotal": 0 },
            "evidenceSpool": { "enabled": false, "filesWrittenTotal": 0, "bytesWrittenTotal": 0,
                "metadataRowsTotal": 0, "orphanFiles": 0, "orphanBytes": 0,
                "recoveredFiles": 0, "checksumMismatchFiles": 0, "pendingDeleteFiles": 0 },
            "killSwitches": { "dbWriterBypassClasses": [], "coalescingDisabledKeys": [], "evidenceSpoolDisabledKinds": [] },
            "thresholds": [], "rollout": {}
        })
    }

    /// SEC-003: absent isStale must default to true (fail-closed).
    #[test]
    fn sec003_absent_is_stale_defaults_to_true() {
        let mut json = minimal_health_json(serde_json::Value::Null);
        json.as_object_mut().unwrap().remove("isStale");
        let gql = GqlStorageHealth::from_storage_health_json(json).expect("from_storage_health_json must succeed");
        assert!(gql.is_stale, "absent isStale must default to true (fail-closed, SEC-003)");
    }

    /// SEC-003: malformed isStale (wrong type) must default to true (fail-closed).
    #[test]
    fn sec003_malformed_is_stale_defaults_to_true() {
        let gql = GqlStorageHealth::from_storage_health_json(minimal_health_json(json!("not-a-bool")))
            .expect("from_storage_health_json must succeed for malformed isStale");
        assert!(gql.is_stale, "malformed isStale must default to true (fail-closed, SEC-003)");
    }

    /// SEC-003: explicit false isStale is preserved (not overridden by the default).
    #[test]
    fn sec003_explicit_false_is_stale_is_preserved() {
        let gql = GqlStorageHealth::from_storage_health_json(minimal_health_json(json!(false)))
            .expect("from_storage_health_json must succeed");
        assert!(!gql.is_stale, "explicit isStale=false must be preserved");
    }

    #[test]
    fn proposal_087_storage_health_v1_preservation() {
        let mut health_json = minimal_health_json(json!(false));
        health_json["updatedAt"] = json!("2024-01-01T00:00:00Z");
        health_json["staleAfterMs"] = json!(1000);
        health_json["dbState"] = json!("HEALTHY");
        health_json["writer"]["alive"] = json!(true);
        health_json["writer"]["writeLockWaitP50Ms"] = json!(1);
        health_json["writer"]["writeLockWaitP95Ms"] = json!(2);
        health_json["wal"] = json!({ "available": true, "sizeBytes": 0, "warnSizeBytes": 100, "criticalSizeBytes": 200, "checkpointDurationP95Ms": 1 });
        health_json["projections"] = json!({ "pendingInvalidations": 5, "projectionLagMs": 100, "latencyMs": 100, "rebuildDurationP95Ms": 10, "coalescedKeysPending": 0, "coalescedMergedTotal": 0, "coalescedFlushAgeP95Ms": null });
        health_json["evidenceSpool"]["enabled"] = json!(true);
        health_json["projectionFreshness"] = json!([]);
        health_json["hotReadGuards"] = json!([]);
        health_json["maintenanceOperations"] = json!([]);
        health_json["rollout"] = json!({ "p087_storage_tiering_status": "active" });

        let health = GqlStorageHealth::from_storage_health_json(health_json).unwrap();
        assert_eq!(health.projections.pending_invalidations, 5);
        assert_eq!(health.projections.projection_lag_ms, Some(100));
    }

    #[test]
    fn proposal_087_hot_read_guard_status_accepts_db_lowercase() {
        let mut health_json = minimal_health_json(json!(true));
        health_json["hotReadGuards"] = json!([
            { "governedSurface": "storage.health", "circuitStatus": "open", "consecutiveSuccesses": 0,
              "consecutiveFailures": 3, "lastViolationKind": "timeout", "wouldOpen": false,
              "lastOpenedAtMs": 1715712000000i64, "retryAfterMs": 1715712030000i64,
              "updatedAtMs": 1715712000000i64, "latencyMs": 500 },
            { "governedSurface": "runs.list", "circuitStatus": "half_open", "consecutiveSuccesses": 1,
              "consecutiveFailures": 0, "wouldOpen": false, "updatedAtMs": 1715712000000i64 }
        ]);
        let health = GqlStorageHealth::from_storage_health_json(health_json).unwrap();
        assert_eq!(health.hot_read_guards[0].circuit_status, GqlCircuitStatusV1::Open);
        assert_eq!(health.hot_read_guards[1].circuit_status, GqlCircuitStatusV1::HalfOpen);
    }
}
