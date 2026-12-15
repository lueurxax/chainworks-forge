use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::ids::{ArtifactId, RunId};

crate::enum_text::impl_text_codec! {
    #[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    pub enum ArtifactFormat {
        #[default]
        Json => "json",
        Markdown => "markdown",
        Diff => "diff",
        Report => "report",
    }
    parse_error("Unknown ArtifactFormat: ");
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Artifact {
    pub id: ArtifactId,
    pub run_id: RunId,
    pub stage_id: String,
    pub agent_id: String,
    pub name: String,
    pub contract_id: String,
    pub format: ArtifactFormat,
    pub file_path: String,
    pub checksum_sha256: Option<String>,
    pub size_bytes: Option<i64>,
    pub provider: String,
    pub model: Option<String>,
    pub created_at: DateTime<Utc>,
    pub is_pinned: bool,
    pub report_kind: Option<String>,
    pub report_version: Option<i64>,
    /// P017 R5 / API-003: direct FK to the `AgentExecution` attempt
    /// that produced this artifact. Used by MCP/GraphQL
    /// `execution_attempts.artifacts` to attribute artifacts per
    /// mediation attempt without `agent_id` correlation. Nullable for
    /// backwards compatibility — pre-R5 artifacts and stage-owned
    /// artifacts that don't need attempt-level attribution may leave
    /// it as None.
    #[serde(default)]
    pub agent_execution_id: Option<String>,
}
