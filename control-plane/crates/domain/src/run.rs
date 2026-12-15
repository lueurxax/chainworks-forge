use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::ids::{IdeaId, RunId};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DeliveryConfiguration {
    pub repo_identifier: String,
    pub repo_root: String,
    pub base_branch: String,
    pub worktree_base_path: String,
    pub target_branch: String,
    #[serde(default)]
    pub release_target_id: Option<String>,
    #[serde(default)]
    pub release_mode: Option<String>,
}

crate::enum_text::impl_text_codec! {
    #[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    pub enum RunStatus {
        #[default]
        Pending => "pending",
        Ready => "ready",
        Running => "running",
        WaitingApproval => "waiting_approval",
        Blocked => "blocked",
        Completed => "completed",
        Failed => "failed",
        Cancelled => "cancelled",
        Cancelling => "cancelling",
    }
    parse_error("Unknown RunStatus: ");
}

impl RunStatus {
    pub fn is_terminal(&self) -> bool {
        matches!(self, Self::Completed | Self::Failed | Self::Cancelled)
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Run {
    pub id: RunId,
    pub idea_id: IdeaId,
    pub status: RunStatus,
    pub workflow_id: String,
    pub workflow_title: String,
    pub workspace_root: String,
    pub artifact_root: String,
    pub started_at: DateTime<Utc>,
    pub completed_at: Option<DateTime<Utc>>,
    pub cancellation_requested_at: Option<DateTime<Utc>>,
    pub cancellation_settled_at: Option<DateTime<Utc>>,
    pub cancellation_settlement_log: Option<String>,
    pub current_state: Option<String>,
    pub workflow_yaml_path: Option<String>,
    pub agent_catalog_yaml_path: Option<String>,
    pub worktree_root: Option<String>,
    pub base_branch: Option<String>,
    pub base_revision: Option<String>,
    pub target_branch: Option<String>,
    pub delivery_configuration_json: Option<String>,
    pub delivery_preflight_json: Option<String>,
    pub workflow_family: Option<String>,
    pub project_key: Option<String>,
    pub risk_class: Option<String>,
    pub stack: Option<String>,
    pub workflow_snapshot_hash: Option<String>,
    pub catalog_snapshot_hash: Option<String>,
    pub workflow_snapshot_json: Option<String>,
    pub catalog_snapshot_json: Option<String>,
    pub drift_detected_at: Option<DateTime<Utc>>,
    pub drift_details_json: Option<String>,
    pub chainworks_meta_root: Option<String>,
    pub review_routing_json: Option<String>,
    pub closeout_readiness_mode: Option<String>,
}

impl Run {
    pub fn uses_versioned_outputs(&self) -> bool {
        self.workflow_snapshot_json
            .as_deref()
            .and_then(|body| serde_json::from_str::<serde_json::Value>(body).ok())
            .is_some_and(|snapshot| {
                snapshot
                    .pointer("/workflow/execution/artifact_transport")
                    .and_then(|mode| mode.as_str())
                    == Some("versioned_api")
            })
    }
}
