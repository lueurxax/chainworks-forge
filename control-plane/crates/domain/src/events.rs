use serde::{Deserialize, Serialize};

use crate::approval::ApprovalDecision;
use crate::ids::{
    ApprovalId, ArtifactId, IdeaId, RoutingReceiptId, RunId, StageExecutionId, SystemExecutionId,
};
use crate::lifecycle::DaemonStatus;
use crate::mediation::MediationConfirmationDecision;
use crate::run::RunStatus;
use crate::stage::StageStatus;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum DomainEvent {
    RunStarted {
        run_id: RunId,
        idea_id: IdeaId,
    },
    RunStatusChanged {
        run_id: RunId,
        status: RunStatus,
    },
    StageStatusChanged {
        run_id: RunId,
        stage_execution_id: StageExecutionId,
        status: StageStatus,
    },
    ApprovalRequested {
        run_id: RunId,
        approval_id: ApprovalId,
        stage_id: String,
    },
    ApprovalResolved {
        approval_id: ApprovalId,
        decision: ApprovalDecision,
    },
    ArtifactCreated {
        run_id: RunId,
        artifact_id: ArtifactId,
    },
    RuntimeStatusChanged {
        run_id: RunId,
        stage_id: String,
        agent_id: String,
        provider: String,
        event_kind: String,
    },
    RuntimeTimelineEvent {
        run_id: RunId,
        stage_id: String,
        agent_id: String,
        provider: String,
        event_kind: String,
        title: String,
        detail: Option<String>,
        surface_label: String,
        session_generation_id: Option<String>,
    },
    DaemonStatusChanged {
        status: DaemonStatus,
    },
    MediationConfirmationResolved {
        run_id: RunId,
        mediation_record_id: String,
        confirmation_subject_id: String,
        decision: MediationConfirmationDecision,
    },
    RoutingCompleted {
        run_id: RunId,
        stage_id: String,
        system_execution_id: SystemExecutionId,
        receipt_id: RoutingReceiptId,
        status: String,
        plan_hash: Option<String>,
    },
    SchedulerBackpressureChanged {
        run_id: Option<String>,
        stage_execution_id: Option<String>,
        provider_family: Option<String>,
        top_reason: String,
        queued_count: i64,
        oldest_queued_age_ms: i64,
        global_queue_depth: i64,
        state: String,
        updated_at: chrono::DateTime<chrono::Utc>,
        stale_after_ms: i64,
    },
    MaintenanceSlotReleaseCasFailed {
        operation_id: String,
        slot_generation: i64,
        error: String,
    },
    SessionEventRecorded {
        run_id: RunId,
    },
}
