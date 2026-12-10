use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::ids::{IdeaId, RunId};

/// Frozen delivery configuration for repo-backed runs (Proposal 007).
/// Matches Swift `DeliveryConfiguration`. Persisted as JSON on the Run.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DeliveryConfiguration {
    /// Repository identity (canonicalized).
    pub repo_identifier: String,
    /// Absolute path to the repository root.
    pub repo_root: String,
    /// Base branch for worktree creation (e.g. "main").
    pub base_branch: String,
    /// Base path for worktree directories.
    pub worktree_base_path: String,
    /// Target branch for the run's worktree.
    pub target_branch: String,
    /// Release target identifier.
    #[serde(default)]
    pub release_target_id: Option<String>,
    /// Release mode: "sandbox" or "staging".
    #[serde(default)]
    pub release_mode: Option<String>,
}

crate::enum_text::impl_text_codec! {
    #[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    pub enum RunStatus {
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
        matches!(
            self,
            RunStatus::Completed | RunStatus::Failed | RunStatus::Cancelled
        )
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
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
    // ── Workflow state machine fields ────────────────────────────────────
    /// Current state in the workflow state machine (e.g. "state_4_proposal_reviewed").
    pub current_state: Option<String>,
    /// Path to the workflow YAML file (stored so the orchestrator can re-compile).
    pub workflow_yaml_path: Option<String>,
    /// Path to the agent catalog YAML file.
    pub agent_catalog_yaml_path: Option<String>,
    // ── Worktree fields (Proposal 007) ──────────────────────────────────
    /// Provisioned worktree root path. Set after `WorktreeProvisioner::provision()`.
    pub worktree_root: Option<String>,
    /// Base branch the worktree was created from (e.g. "main").
    pub base_branch: Option<String>,
    /// Base revision (commit hash) at the time of worktree provisioning.
    pub base_revision: Option<String>,
    /// Target branch created for the worktree (e.g. "cw/auth-flow/a1b2c3d4").
    pub target_branch: Option<String>,
    /// Frozen delivery configuration JSON (Proposal 007).
    /// Set at run start for repo-backed runs. Consumed by WorktreeProvisioner,
    /// RepoSafetyGuard, release agents, and evidence export.
    pub delivery_configuration_json: Option<String>,
    /// Frozen delivery preflight result JSON (Proposal 048).
    /// Set when delivery configuration is validated successfully at run start.
    pub delivery_preflight_json: Option<String>,
    // ── Steward analysis fields (Proposal 049) ──────────────────────────
    /// Frozen primary cohort family from parsed workflow metadata.
    pub workflow_family: Option<String>,
    /// Frozen project key copied from the owning Idea at run creation.
    pub project_key: Option<String>,
    /// Frozen risk class from parsed workflow metadata.
    pub risk_class: Option<String>,
    /// Frozen stack identifier from parsed workflow metadata.
    pub stack: Option<String>,
    /// SHA-256 over canonical parsed workflow snapshot JSON.
    pub workflow_snapshot_hash: Option<String>,
    /// SHA-256 over canonical parsed agent-catalog snapshot JSON.
    pub catalog_snapshot_hash: Option<String>,
    /// Canonical parsed workflow snapshot JSON captured at run creation.
    pub workflow_snapshot_json: Option<String>,
    /// Canonical parsed agent-catalog snapshot JSON captured at run creation.
    pub catalog_snapshot_json: Option<String>,
    /// Drift timestamp when a later daemon check detects definition/config drift.
    pub drift_detected_at: Option<DateTime<Utc>>,
    /// Canonical drift details JSON.
    pub drift_details_json: Option<String>,
    // ── Per-run workspace isolation (Proposal 050) ──────────────────────
    /// Per-run meta root, e.g. `.chainworks/runs/{run_id}`.
    /// When set, all YAML `${CHAINWORKS_META_ROOT:-.chainworks}` templates
    /// resolve to this path instead of the shared `.chainworks/`.
    /// NULL for legacy pre-P050 runs (fallback to template default).
    pub chainworks_meta_root: Option<String>,
    // ── P060: Frozen review routing options ─────────────────────────────
    /// JSON-encoded `ReviewRoutingOptions` frozen at run start.
    /// Controls how proposal reviewers are selected for this run.
    /// NULL for runs that use legacy fixed routing.
    pub review_routing_json: Option<String>,
    // ── P077: Frozen closeout readiness mode ────────────────────────────
    /// Closeout readiness mode frozen from workflow snapshot metadata at run admission.
    /// NULL → LegacyFallbackAdvisory (accessor default).
    /// Values: "advisory" | "enforcement"
    pub closeout_readiness_mode: Option<String>,
}

impl Run {
    /// Select only from the snapshot stored with this run. An old run keeps its file transport.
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
