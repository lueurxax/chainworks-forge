use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::ids::IdeaId;

crate::enum_text::impl_text_codec! {
    #[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    pub enum IdeaStatus {
        #[default]
        Draft => "draft",
        Active => "active",
        Archived => "archived",
    }
    parse_error("Unknown IdeaStatus: ");
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Idea {
    pub id: IdeaId,
    pub title: String,
    pub body: String,
    pub workspace_root_path: Option<String>,
    /// Optional stable project cohort key. New P049 runs freeze this onto Run;
    /// missing values fall back to `untagged` at run creation.
    pub project_key: Option<String>,
    pub status: IdeaStatus,
    pub created_at: DateTime<Utc>,
    pub archived_at: Option<DateTime<Utc>>,
}
