use super::{ReplayPolicy, WriteClass, WriteLane, WriteOperation};

pub(crate) fn operation(
    class: WriteClass,
    operation_name: &'static str,
    idempotency_key: impl Into<String>,
) -> WriteOperation {
    let (lane, replay_policy) = match class {
        WriteClass::A => (WriteLane::CriticalBarrier, ReplayPolicy::NaturalKey),
        WriteClass::B => (WriteLane::CoalescedProjection, ReplayPolicy::LastWriterWins),
        WriteClass::C => (
            WriteLane::EvidenceMetadata,
            ReplayPolicy::ChecksumIdempotent,
        ),
        WriteClass::D => (WriteLane::TelemetryRollup, ReplayPolicy::TelemetryMerge),
    };
    WriteOperation {
        class,
        lane,
        operation_name,
        expected_rows: 1,
        batchable: class == WriteClass::B,
        barrier: class == WriteClass::A,
        deadline: class.default_deadline(),
        deadline_reason: None,
        idempotency_key: idempotency_key.into(),
        replay_policy,
        observed_at: None,
    }
}
