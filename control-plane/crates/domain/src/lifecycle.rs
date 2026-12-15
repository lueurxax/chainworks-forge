use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

crate::enum_text::impl_text_codec! {
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    pub enum DaemonLifecycleState {
        #[default]
        NotStarted => "not_started",
        Starting => "starting",
        Ready => "ready",
        Degraded => "degraded",
        Restarting => "restarting",
        Failed => "failed",
        Shutdown => "shutdown",
    }
}

impl DaemonLifecycleState {
    pub fn is_serving(self) -> bool {
        matches!(self, Self::Ready | Self::Degraded)
    }

    pub fn is_live(self) -> bool {
        matches!(self, Self::Starting | Self::Ready | Self::Degraded)
    }

    pub fn is_terminal(self) -> bool {
        matches!(self, Self::Failed | Self::Shutdown)
    }
}

crate::enum_text::impl_text_codec! {
    #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    pub enum DegradedKind {
        BackgroundExecutorStalled => "background_executor_stalled",
        AcpRuntimeUnavailable => "acp_runtime_unavailable",
        StaleProjection => "stale_projection",
        AuthPrincipalTableUnreadable => "auth_principal_table_unreadable",
        DiskSpaceLow => "disk_space_low",
    }
}

crate::enum_text::impl_text_codec! {
    #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    pub enum FailureKind {
        MigrationFailed => "migration_failed",
        SchemaNewerThanBinary => "schema_newer_than_binary",
        BackupFailed => "backup_failed",
        CrashLoopBudgetExhausted => "crash_loop_budget_exhausted",
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DegradedReason {
    pub kind: DegradedKind,
    pub detail: String,
    pub since: DateTime<Utc>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct FailureReason {
    pub kind: FailureKind,
    pub detail: String,
    pub since: DateTime<Utc>,
    pub backup_path: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum XcodeBrokerHealthState {
    Disabled,
    Healthy,
    Degraded,
    Failed,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct XcodeBrokerHealthSnapshot {
    pub state: XcodeBrokerHealthState,
    pub reason_code: String,
    pub can_acquire_new_xcode_leases: bool,
    pub active_lease_count: usize,
    pub initialize_queue_depth: usize,
    pub last_transition_at: String,
    pub operator_message: String,
    pub pool_id: String,
    pub active_leases: usize,
    pub queued_leases: usize,
    pub max_active_leases: usize,
    pub max_queued_leases: usize,
    pub broker_disabled: bool,
    pub backend_available: bool,
    pub observation_persistence_failures: u64,
    pub stale_lease_count: usize,
    pub backend_session_count: usize,
    pub helper_cleanup_reaped_leases_total: u64,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct DaemonStatus {
    pub state: DaemonLifecycleState,
    pub schema_version: u32,
    pub binary_schema_version: u32,
    pub build_sha: String,
    pub started_at: Option<DateTime<Utc>>,
    pub last_state_change_at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub degraded: Vec<DegradedReason>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub startup_phase: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub startup_phase_started_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure: Option<FailureReason>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub xcode_broker_health: Option<XcodeBrokerHealthSnapshot>,
    pub restart_count_since_boot: u32,
    pub pid: u32,
}

impl DaemonStatus {
    pub fn initial(binary_schema_version: u32, build_sha: impl Into<String>) -> Self {
        Self {
            binary_schema_version,
            build_sha: build_sha.into(),
            last_state_change_at: Utc::now(),
            pid: std::process::id(),
            ..Self::default()
        }
    }

    pub fn check_failure_invariant(&self) -> Result<(), &'static str> {
        match (self.state, &self.failure) {
            (DaemonLifecycleState::Failed, Some(_)) => Ok(()),
            (DaemonLifecycleState::Failed, None) => Err("state == Failed but failure is None"),
            (_, Some(_)) => Err("state != Failed but failure is Some"),
            (_, None) => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn daemon_lifecycle_state_serializes_snake_case() {
        assert_eq!(
            serde_json::to_string(&DaemonLifecycleState::Ready).unwrap(),
            "\"ready\""
        );
        assert_eq!(
            serde_json::to_string(&FailureKind::SchemaNewerThanBinary).unwrap(),
            "\"schema_newer_than_binary\""
        );
    }

    #[test]
    fn daemon_lifecycle_state_predicates() {
        use DaemonLifecycleState::*;
        assert!(Ready.is_live() && Degraded.is_live() && Starting.is_live() && !Failed.is_live());
        assert!(Ready.is_serving() && Degraded.is_serving() && !Failed.is_serving());
        assert!(Failed.is_terminal() && Shutdown.is_terminal() && !Ready.is_terminal());
    }

    #[test]
    fn degraded_kind_and_failure_kind_are_disjoint_type_level() {
        let _d: DegradedKind = DegradedKind::BackgroundExecutorStalled;
        let _f: FailureKind = FailureKind::MigrationFailed;
    }

    #[test]
    fn daemon_status_initial_has_no_failure() {
        let s = DaemonStatus::initial(14, "abc123");
        assert_eq!(
            (s.state, s.binary_schema_version, s.build_sha.as_str()),
            (DaemonLifecycleState::NotStarted, 14, "abc123")
        );
        assert!(
            s.failure.is_none() && s.degraded.is_empty() && s.check_failure_invariant().is_ok()
        );
    }

    #[test]
    fn daemon_status_failure_invariant_catches_violations() {
        let mut s = DaemonStatus::initial(14, "sha");
        let reason = |detail: &str, backup: Option<&str>| FailureReason {
            kind: FailureKind::MigrationFailed,
            detail: detail.into(),
            since: Utc::now(),
            backup_path: backup.map(Into::into),
        };
        s.failure = Some(reason("forced", None));
        assert!(s.check_failure_invariant().is_err());
        s.state = DaemonLifecycleState::Failed;
        s.failure = None;
        assert!(s.check_failure_invariant().is_err());
        s.failure = Some(reason("ok", Some("/tmp/db.backup-1-v0-to-v14.sqlite")));
        assert!(s.check_failure_invariant().is_ok());
    }

    #[test]
    fn failure_reason_backup_path_round_trips_through_json() {
        let r = FailureReason {
            kind: FailureKind::MigrationFailed,
            detail: "CREATE TABLE foo: unique constraint violation".into(),
            since: Utc::now(),
            backup_path: Some("/Users/~/.../db.backup-1713435900-v12-to-v14.sqlite".into()),
        };
        let json = serde_json::to_string(&r).unwrap();
        assert!(json.contains("\"kind\":\"migration_failed\"") && json.contains("backup_path"));
        assert_eq!(
            serde_json::from_str::<FailureReason>(&json)
                .unwrap()
                .backup_path,
            r.backup_path
        );
    }

    #[test]
    fn daemon_status_omits_empty_degraded_and_none_failure_in_json() {
        let json = serde_json::to_string(&DaemonStatus::initial(14, "sha")).unwrap();
        assert!(!json.contains("degraded") && !json.contains("failure"));
    }
}
