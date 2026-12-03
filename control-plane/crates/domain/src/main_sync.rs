//! P064: Domain types for run worktree main sync and cross-run knowledge transfer.
//!
//! Phase 0 contract freeze — these types define the worktree access mode,
//! mutation barrier schema, main sync attempt states, and knowledge capsule
//! attachment shapes. No I/O; pure domain types only.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

// ── Worktree access mode contract (p064-0-11) ─────────────────────────

crate::enum_text::impl_text_codec! {
    /// Declares how a work item or system task accesses a run's worktree.
    ///
    /// Review agents that read directly from the implementation worktree must
    /// declare `Read`; write-enabled implementation work declares `Write`.
    /// The scheduler must not claim new read or write work for a worktree
    /// resource key while a sync barrier is active.
    #[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    pub enum WorktreeAccessMode {
        /// Work item does not touch the worktree filesystem.
        None => "none",
        /// Work item reads from the worktree (e.g. review agents).
        Read => "read",
        /// Work item writes to the worktree (e.g. implementation agents).
        Write => "write",
    }
    parse_error("unknown worktree_access_mode: ");
}

impl Default for WorktreeAccessMode {
    fn default() -> Self {
        Self::None
    }
}

// ── Worktree mutation barrier contract (p064-0-12) ─────────────────────

crate::enum_text::impl_text_codec! {
    /// Status of a worktree mutation barrier lease.
    #[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    pub enum BarrierStatus {
        /// Barrier has been requested but not yet acquired (consumers active).
        Pending => "pending",
        /// Barrier is actively held — no worktree consumers may proceed.
        Active => "active",
        /// Barrier was released normally after sync completed.
        Released => "released",
        /// Barrier was stolen from a stale owner (heartbeat expired).
        Stolen => "stolen",
        /// Barrier acquisition failed (e.g. fail-closed on missing metadata).
        Failed => "failed",
    }
    parse_error("unknown barrier_status: ");
}

crate::enum_text::impl_text_codec! {
    /// Identifies the system owner that holds or requests a barrier.
    #[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    pub enum BarrierOwnerKind {
        MainSync => "main_sync",
        StartupRepair => "startup_repair",
    }
}

/// A worktree mutation barrier lease record.
///
/// While the barrier is active, the scheduler must not claim new read or
/// write work items for the same `worktree_resource_key`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct WorktreeMutationBarrier {
    pub id: String,
    pub run_id: String,
    pub worktree_resource_key: String,
    pub owner_id: String,
    pub owner_kind: BarrierOwnerKind,
    pub status: BarrierStatus,
    pub reason: String,
    pub acquired_at: Option<DateTime<Utc>>,
    pub released_at: Option<DateTime<Utc>>,
    pub heartbeat_at: Option<DateTime<Utc>>,
    pub expires_at: DateTime<Utc>,
    pub created_at: DateTime<Utc>,
}

// ── Main sync attempt states ───────────────────────────────────────────

crate::enum_text::impl_text_codec! {
    /// Lifecycle status of a single main-sync attempt.
    #[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    pub enum MainSyncAttemptStatus {
        /// Request queued, waiting for barrier or prerequisites.
        Pending => "pending",
        /// Barrier requested but active consumers block acquisition.
        WaitingForBarrier => "waiting_for_barrier",
        /// Barrier acquired, inspecting worktree state.
        Inspecting => "inspecting",
        /// Local main is already ancestor — no merge needed.
        NoOp => "no_op",
        /// Preserving dirty work before merge.
        Preserving => "preserving",
        /// Running git merge (fast-forward or normal).
        Merging => "merging",
        /// Merge completed successfully.
        Succeeded => "succeeded",
        /// Merge produced conflicts; abort completed, resolver queued.
        Conflicted => "conflicted",
        /// Attempt failed (preservation, merge, or abort error).
        Failed => "failed",
        /// Requires operator intervention to reconcile inconsistent state.
        RecoveryRequired => "recovery_required",
    }
    parse_error("unknown main_sync_attempt_status: ");
}

crate::enum_text::impl_text_codec! {
    /// Resolver terminal result for a conflict-resolution pass.
    #[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    pub enum ResolverResult {
        Resolved => "resolved",
        Retryable => "retryable",
        Failed => "failed",
        RecoveryRequired => "recovery_required",
    }
}

// ── Knowledge capsule types ────────────────────────────────────────────

crate::enum_text::impl_text_codec! {
    /// Status of a persisted knowledge capsule.
    #[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    pub enum KnowledgeCapsuleStatus {
        /// Capsule emitted and available for matching.
        Active => "active",
        /// Capsule ignored by operator.
        Ignored => "ignored",
        /// Capsule expired (TTL exceeded).
        Expired => "expired",
    }
}

crate::enum_text::impl_text_codec! {
    /// Match rule kind used when attaching a capsule to a run.
    #[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    pub enum CapsuleMatchRule {
        ProposalId => "proposal_id",
        OverlappingFiles => "overlapping_files",
        SharedReferenceDoc => "shared_reference_doc",
        SharedWorkflowState => "shared_workflow_state",
        SharedSubsystemTag => "shared_subsystem_tag",
        OperatorPin => "operator_pin",
    }
}

// ── Active consumer readback ───────────────────────────────────────────

/// Projected summary of an active worktree consumer blocking a barrier.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ActiveWorktreeConsumer {
    pub consumer_kind: String,
    pub work_item_id: Option<String>,
    pub system_owner_id: Option<String>,
    pub access_mode: WorktreeAccessMode,
    pub barrier_reason: String,
    pub started_at: DateTime<Utc>,
    pub lease_expires_at: Option<DateTime<Utc>>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn worktree_access_mode_roundtrip() {
        for mode in &[
            WorktreeAccessMode::None,
            WorktreeAccessMode::Read,
            WorktreeAccessMode::Write,
        ] {
            let s = mode.to_string();
            let parsed: WorktreeAccessMode = s.parse().unwrap();
            assert_eq!(*mode, parsed);

            let json = serde_json::to_value(mode).unwrap();
            let deserialized: WorktreeAccessMode = serde_json::from_value(json).unwrap();
            assert_eq!(*mode, deserialized);
        }
    }

    #[test]
    fn worktree_access_mode_default_is_none() {
        assert_eq!(WorktreeAccessMode::default(), WorktreeAccessMode::None);
    }

    #[test]
    fn barrier_status_roundtrip() {
        for status in &[
            BarrierStatus::Pending,
            BarrierStatus::Active,
            BarrierStatus::Released,
            BarrierStatus::Stolen,
            BarrierStatus::Failed,
        ] {
            let s = status.to_string();
            let parsed: BarrierStatus = s.parse().unwrap();
            assert_eq!(*status, parsed);
        }
    }

    #[test]
    fn main_sync_attempt_status_roundtrip() {
        for status in &[
            MainSyncAttemptStatus::Pending,
            MainSyncAttemptStatus::WaitingForBarrier,
            MainSyncAttemptStatus::Inspecting,
            MainSyncAttemptStatus::NoOp,
            MainSyncAttemptStatus::Preserving,
            MainSyncAttemptStatus::Merging,
            MainSyncAttemptStatus::Succeeded,
            MainSyncAttemptStatus::Conflicted,
            MainSyncAttemptStatus::Failed,
            MainSyncAttemptStatus::RecoveryRequired,
        ] {
            let s = status.to_string();
            let parsed: MainSyncAttemptStatus = s.parse().unwrap();
            assert_eq!(*status, parsed);
        }
    }

    #[test]
    fn knowledge_capsule_status_roundtrip() {
        for status in &[
            KnowledgeCapsuleStatus::Active,
            KnowledgeCapsuleStatus::Ignored,
            KnowledgeCapsuleStatus::Expired,
        ] {
            let s = status.to_string();
            let parsed: KnowledgeCapsuleStatus =
                serde_json::from_value(serde_json::json!(s)).unwrap();
            assert_eq!(*status, parsed);
        }
    }

    #[test]
    fn capsule_match_rule_serde_snake_case() {
        assert_eq!(
            serde_json::to_value(CapsuleMatchRule::OverlappingFiles).unwrap(),
            serde_json::Value::String("overlapping_files".into())
        );
        assert_eq!(
            serde_json::to_value(CapsuleMatchRule::OperatorPin).unwrap(),
            serde_json::Value::String("operator_pin".into())
        );
    }
}
