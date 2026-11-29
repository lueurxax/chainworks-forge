use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::ids::{RunId, StageExecutionId};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StageStatus {
    Pending,
    Ready,
    Running,
    WaitingApproval,
    Blocked,
    Completed,
    Failed,
    Skipped,
}

crate::enum_text::impl_text_codec! {
    StageStatus, "Unknown StageStatus: ";
    Pending => "pending",
    Ready => "ready",
    Running => "running",
    WaitingApproval => "waiting_approval",
    Blocked => "blocked",
    Completed => "completed",
    Failed => "failed",
    Skipped => "skipped",
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StageSettlementKind {
    Completed,
    Skipped,
    Failed,
}

crate::enum_text::impl_text_codec! {
    StageSettlementKind, "Unknown StageSettlementKind: ";
    Completed => "completed",
    Skipped => "skipped",
    Failed => "failed",
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct StageExecution {
    pub id: StageExecutionId,
    pub run_id: RunId,
    pub stage_id: String,
    pub label: String,
    pub status: StageStatus,
    pub iteration: i64,
    pub attempt_number: i64,
    pub settlement_kind: Option<StageSettlementKind>,
    pub started_at: DateTime<Utc>,
    pub completed_at: Option<DateTime<Utc>>,
    // ── Workflow-driven fields (populated when run is backed by YAML) ────
    /// Agent ID from the workflow state's `owner` field.
    pub owner_agent: Option<String>,
    /// Resolved ACP provider name ("claude", "codex", "gemini", etc.).
    pub provider: Option<String>,
    /// Resolved model from the backend profile.
    pub model: Option<String>,
    /// State type from the workflow: "start", "end", "manual_gate", or None.
    pub stage_type: Option<String>,
    /// Canonical stage-owned validation failure JSON (Proposal 048).
    pub validation_failure_json: Option<String>,
    /// Canonical stage-owned failed-stage evidence packet JSON (Proposal 048).
    pub evidence_packet_json: Option<String>,
    /// Canonical stage-owned recovery action snapshot JSON (Proposal 048).
    pub recovery_snapshot_json: Option<String>,
    /// Stage-owned reason for retry creation, consumed by Steward metrics.
    pub retry_reason: Option<String>,
}
