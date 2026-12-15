use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

crate::enum_text::impl_text_codec! {
    #[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    pub enum WorktreeAccessMode {
        #[default]
        None => "none",
        Read => "read",
        Write => "write",
    }
    parse_error("unknown worktree_access_mode: ");
}

crate::enum_text::impl_text_codec! {
    #[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    pub enum BarrierStatus {
        Pending => "pending",
        Active => "active",
        Released => "released",
        Stolen => "stolen",
        Failed => "failed",
    }
    parse_error("unknown barrier_status: ");
}

crate::enum_text::impl_text_codec! {
    #[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    pub enum BarrierOwnerKind {
        MainSync => "main_sync",
        StartupRepair => "startup_repair",
    }
}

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

crate::enum_text::impl_text_codec! {
    #[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    pub enum MainSyncAttemptStatus {
        Pending => "pending",
        WaitingForBarrier => "waiting_for_barrier",
        Inspecting => "inspecting",
        NoOp => "no_op",
        Preserving => "preserving",
        Merging => "merging",
        Succeeded => "succeeded",
        Conflicted => "conflicted",
        Failed => "failed",
        RecoveryRequired => "recovery_required",
    }
    parse_error("unknown main_sync_attempt_status: ");
}

crate::enum_text::impl_text_codec! {
    #[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    pub enum KnowledgeCapsuleStatus {
        Active => "active",
        Ignored => "ignored",
        Expired => "expired",
    }
}

crate::enum_text::impl_text_codec! {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn worktree_access_mode_roundtrip() {
        use WorktreeAccessMode as M;
        for m in [M::None, M::Read, M::Write] {
            assert_eq!(m.to_string().parse::<M>().unwrap(), m);
            let j = serde_json::to_value(m).unwrap();
            assert_eq!(serde_json::from_value::<M>(j).unwrap(), m);
        }
    }

    #[test]
    fn worktree_access_mode_default_is_none() {
        assert_eq!(WorktreeAccessMode::default(), WorktreeAccessMode::None);
    }

    #[test]
    fn barrier_status_roundtrip() {
        use BarrierStatus::*;
        for s in [Pending, Active, Released, Stolen, Failed] {
            assert_eq!(s.to_string().parse::<BarrierStatus>().unwrap(), s);
        }
    }

    #[test]
    fn main_sync_attempt_status_roundtrip() {
        use MainSyncAttemptStatus::*;
        for s in [
            Pending,
            WaitingForBarrier,
            Inspecting,
            NoOp,
            Preserving,
            Merging,
            Succeeded,
            Conflicted,
            Failed,
            RecoveryRequired,
        ] {
            assert_eq!(s.to_string().parse::<MainSyncAttemptStatus>().unwrap(), s);
        }
    }

    #[test]
    fn knowledge_capsule_status_roundtrip() {
        use KnowledgeCapsuleStatus as K;
        for s in [K::Active, K::Ignored, K::Expired] {
            assert_eq!(
                serde_json::from_value::<K>(serde_json::json!(s.to_string())).unwrap(),
                s
            );
        }
    }

    #[test]
    fn capsule_match_rule_serde_snake_case() {
        assert_eq!(
            serde_json::to_value(CapsuleMatchRule::OverlappingFiles).unwrap(),
            "overlapping_files"
        );
        assert_eq!(
            serde_json::to_value(CapsuleMatchRule::OperatorPin).unwrap(),
            "operator_pin"
        );
    }
}
