//! Write classification types for `DbWriter` operations.

use std::time::Duration;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum WriteClass {
    A,
    B,
    C,
    D,
}

impl WriteClass {
    pub const fn default_deadline(self) -> Duration {
        match self {
            Self::A => Duration::from_millis(2000),
            Self::B | Self::D => Duration::from_millis(1000),
            Self::C => Duration::from_millis(5000),
        }
    }

    pub const MAX_CLASS_A_DEADLINE: Duration = Duration::from_millis(5_000);

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::A => "A",
            Self::B => "B",
            Self::C => "C",
            Self::D => "D",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum WriteLane {
    CriticalBarrier,
    OperatorCommand,
    ProjectionInvalidation,
    CoalescedProjection,
    EvidenceMetadata,
    TelemetryRollup,
}

impl WriteLane {
    pub const fn capacity(self) -> usize {
        match self {
            Self::CriticalBarrier | Self::TelemetryRollup => 1024,
            Self::OperatorCommand => 512,
            Self::ProjectionInvalidation | Self::EvidenceMetadata => 2048,
            Self::CoalescedProjection => 4096,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::CriticalBarrier => "critical_barrier",
            Self::OperatorCommand => "operator_command",
            Self::ProjectionInvalidation => "projection_invalidation",
            Self::CoalescedProjection => "coalesced_projection",
            Self::EvidenceMetadata => "evidence_metadata",
            Self::TelemetryRollup => "telemetry_rollup",
        }
    }

    /// Index of this lane in [`crate::writer::DB_WRITER_LANES`].
    pub const fn drain_order_index(self) -> usize {
        match self {
            Self::CriticalBarrier => 0,
            Self::OperatorCommand => 1,
            Self::ProjectionInvalidation => 2,
            Self::CoalescedProjection => 3,
            Self::EvidenceMetadata => 4,
            Self::TelemetryRollup => 5,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReplayPolicy {
    NaturalKey,
    LastWriterWins,
    ChecksumIdempotent,
    CallerGuarded,
    TelemetryMerge,
}

#[derive(Debug, Clone)]
pub struct WriteOperation {
    pub class: WriteClass,
    pub lane: WriteLane,
    pub operation_name: &'static str,
    pub expected_rows: u32,
    pub batchable: bool,
    pub barrier: bool,
    pub deadline: Duration,
    pub deadline_reason: Option<&'static str>,
    pub idempotency_key: String,
    pub replay_policy: ReplayPolicy,
    pub observed_at: Option<u64>,
}

impl WriteOperation {
    fn reject(&self, reason: &'static str) -> WriteResult {
        WriteResult::WriteRejected {
            lane: self.lane.as_str(),
            capacity: self.lane.capacity(),
            queued_depth: 0,
            oldest_queued_ms: None,
            operation_name: self.operation_name,
            reason,
        }
    }

    pub fn validate(&self) -> Result<(), WriteResult> {
        let class_lane_ok = match self.lane {
            WriteLane::CriticalBarrier | WriteLane::OperatorCommand => {
                matches!(self.class, WriteClass::A)
            }
            WriteLane::ProjectionInvalidation => matches!(self.class, WriteClass::A | WriteClass::B),
            WriteLane::CoalescedProjection => matches!(self.class, WriteClass::B),
            WriteLane::EvidenceMetadata => matches!(self.class, WriteClass::C),
            WriteLane::TelemetryRollup => matches!(self.class, WriteClass::D),
        };
        if !class_lane_ok {
            return Err(self.reject("class_lane_incompatible"));
        }
        if self.class == WriteClass::A && !self.barrier {
            return Err(self.reject("class_a_barrier_required"));
        }
        let replay_ok = match self.class {
            WriteClass::A => {
                matches!(
                    self.replay_policy,
                    ReplayPolicy::NaturalKey | ReplayPolicy::CallerGuarded
                )
            }
            WriteClass::B => matches!(self.replay_policy, ReplayPolicy::LastWriterWins),
            WriteClass::C => matches!(self.replay_policy, ReplayPolicy::ChecksumIdempotent),
            WriteClass::D => matches!(self.replay_policy, ReplayPolicy::TelemetryMerge),
        };
        if !replay_ok {
            return Err(self.reject("replay_policy_class_mismatch"));
        }
        if self.class == WriteClass::A
            && self.deadline > WriteClass::MAX_CLASS_A_DEADLINE
            && self.deadline_reason.is_none()
        {
            return Err(self.reject("deadline_exceeds_policy"));
        }
        if self.idempotency_key.len() > 1024 {
            return Err(self.reject("idempotency_key_too_long"));
        }
        if self.idempotency_key.bytes().any(|b| b < 0x20 || b == 0x7f) {
            return Err(self.reject("idempotency_key_invalid"));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WriteResult {
    Committed,
    Coalesced,
    DroppedTelemetry,
    WriteRejected {
        lane: &'static str,
        capacity: usize,
        queued_depth: usize,
        oldest_queued_ms: Option<u64>,
        operation_name: &'static str,
        reason: &'static str,
    },
    WriteTimeout,
    WriteBusyExhausted,
    WriteFailed,
}

impl WriteResult {
    pub fn is_committed(&self) -> bool {
        matches!(self, Self::Committed)
    }

    pub fn is_success(&self) -> bool {
        matches!(
            self,
            Self::Committed | Self::Coalesced | Self::DroppedTelemetry
        )
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Committed => "committed",
            Self::Coalesced => "coalesced",
            Self::DroppedTelemetry => "dropped_telemetry",
            Self::WriteRejected { .. } => "write_rejected",
            Self::WriteTimeout => "write_timeout",
            Self::WriteBusyExhausted => "write_busy_exhausted",
            Self::WriteFailed => "write_failed",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SpoolWriteOutcome {
    Written,
    Timeout,
    Failed,
}

pub const METRIC_EVIDENCE_SPOOL_FSYNC_TIMEOUT_TOTAL: &str = "evidence_spool_fsync_timeout_total";
pub const METRIC_EVIDENCE_METADATA_CONFLICT_TOTAL: &str = "evidence_metadata_conflict_total";
pub const METRIC_LANE_STARVATION_TOTAL: &str = "lane_starvation_total";

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    fn op(class: WriteClass, key: impl Into<String>) -> WriteOperation {
        let (lane, replay_policy) = match class {
            WriteClass::A => (WriteLane::CriticalBarrier, ReplayPolicy::NaturalKey),
            WriteClass::B => (WriteLane::CoalescedProjection, ReplayPolicy::LastWriterWins),
            WriteClass::C => (WriteLane::EvidenceMetadata, ReplayPolicy::ChecksumIdempotent),
            WriteClass::D => (WriteLane::TelemetryRollup, ReplayPolicy::TelemetryMerge),
        };
        WriteOperation {
            class,
            lane,
            operation_name: "test_op",
            expected_rows: 1,
            batchable: class == WriteClass::B,
            barrier: class == WriteClass::A,
            deadline: class.default_deadline(),
            deadline_reason: None,
            idempotency_key: key.into(),
            replay_policy,
            observed_at: None,
        }
    }

    fn assert_rejected(result: Result<(), WriteResult>, expected: &'static str) {
        assert!(
            matches!(result, Err(WriteResult::WriteRejected { reason, .. }) if reason == expected),
            "expected WriteRejected({expected}), got {result:?}"
        );
    }

    #[test]
    fn write_result_tokens_and_success_semantics() {
        let variants = [
            WriteResult::Committed,
            WriteResult::Coalesced,
            WriteResult::DroppedTelemetry,
            op(WriteClass::A, "k").reject("lane_saturated"),
            WriteResult::WriteTimeout,
            WriteResult::WriteBusyExhausted,
            WriteResult::WriteFailed,
        ];
        let tokens: HashSet<_> = variants.iter().map(WriteResult::as_str).collect();
        assert_eq!(tokens.len(), variants.len());
        assert!(WriteResult::Committed.is_committed() && WriteResult::Committed.is_success());
        assert!(WriteResult::Coalesced.is_success() && !WriteResult::Coalesced.is_committed());
        assert!(WriteResult::DroppedTelemetry.is_success());
        assert!(!WriteResult::WriteTimeout.is_success());
        assert!(!WriteResult::WriteBusyExhausted.is_success());
        assert!(!WriteResult::WriteFailed.is_success());
        let _ = (SpoolWriteOutcome::Written, SpoolWriteOutcome::Timeout, SpoolWriteOutcome::Failed);
    }

    #[test]
    fn write_class_deadlines_and_lane_capacities() {
        assert_eq!(WriteClass::A.default_deadline(), Duration::from_millis(2000));
        assert_eq!(WriteClass::B.default_deadline(), Duration::from_millis(1000));
        assert_eq!(WriteClass::C.default_deadline(), Duration::from_millis(5000));
        assert_eq!(WriteClass::D.default_deadline(), Duration::from_millis(1000));
        assert_eq!(WriteLane::CriticalBarrier.capacity(), 1024);
        assert_eq!(WriteLane::OperatorCommand.capacity(), 512);
        assert_eq!(WriteLane::ProjectionInvalidation.capacity(), 2048);
        assert_eq!(WriteLane::CoalescedProjection.capacity(), 4096);
        assert_eq!(WriteLane::EvidenceMetadata.capacity(), 2048);
        assert_eq!(WriteLane::TelemetryRollup.capacity(), 1024);
    }

    #[test]
    fn validate_enforces_deadlines_keys_and_class_compatibility() {
        assert!(op(WriteClass::A, "run-1/stage-1/agent-1").validate().is_ok());
        assert!(op(WriteClass::C, "run-1/evidence/ts.jsonl").validate().is_ok());
        assert!(op(WriteClass::D, "metric-bucket-1").validate().is_ok());
        assert!(WriteOperation {
            deadline: WriteClass::MAX_CLASS_A_DEADLINE,
            ..op(WriteClass::A, "k")
        }.validate().is_ok());
        assert!(WriteOperation {
            deadline: Duration::from_millis(10_000),
            deadline_reason: Some("extended durable window"),
            ..op(WriteClass::A, "k")
        }.validate().is_ok());
        assert!(WriteOperation {
            lane: WriteLane::ProjectionInvalidation,
            ..op(WriteClass::A, "k")
        }.validate().is_ok());
        assert!(WriteOperation {
            lane: WriteLane::ProjectionInvalidation,
            observed_at: Some(1),
            ..op(WriteClass::B, "k")
        }.validate().is_ok());
        assert!(WriteOperation {
            replay_policy: ReplayPolicy::CallerGuarded,
            ..op(WriteClass::A, "k")
        }.validate().is_ok());
        assert!(op(WriteClass::A, "a".repeat(1024)).validate().is_ok());

        assert_rejected(
            WriteOperation { deadline: Duration::from_millis(15_000), ..op(WriteClass::A, "k") }.validate(),
            "deadline_exceeds_policy",
        );
        assert_rejected(op(WriteClass::A, "a".repeat(1025)).validate(), "idempotency_key_too_long");
        assert_rejected(op(WriteClass::A, "run-1/a\x00b").validate(), "idempotency_key_invalid");
        assert_rejected(op(WriteClass::A, "run-1/a\nb").validate(), "idempotency_key_invalid");
        assert_rejected(
            WriteOperation { class: WriteClass::D, barrier: false, replay_policy: ReplayPolicy::TelemetryMerge, ..op(WriteClass::A, "k") }.validate(),
            "class_lane_incompatible",
        );
        assert_rejected(
            WriteOperation { lane: WriteLane::OperatorCommand, class: WriteClass::B, barrier: false, replay_policy: ReplayPolicy::LastWriterWins, ..op(WriteClass::A, "k") }.validate(),
            "class_lane_incompatible",
        );
        assert_rejected(
            WriteOperation { lane: WriteLane::CoalescedProjection, ..op(WriteClass::C, "k") }.validate(),
            "class_lane_incompatible",
        );
        assert_rejected(
            WriteOperation { barrier: false, ..op(WriteClass::A, "k") }.validate(),
            "class_a_barrier_required",
        );
        assert_rejected(
            WriteOperation { replay_policy: ReplayPolicy::LastWriterWins, ..op(WriteClass::A, "k") }.validate(),
            "replay_policy_class_mismatch",
        );
        assert_rejected(
            WriteOperation { replay_policy: ReplayPolicy::NaturalKey, ..op(WriteClass::B, "k") }.validate(),
            "replay_policy_class_mismatch",
        );
        assert_rejected(
            WriteOperation { replay_policy: ReplayPolicy::TelemetryMerge, ..op(WriteClass::C, "k") }.validate(),
            "replay_policy_class_mismatch",
        );
    }
}
