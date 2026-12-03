use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::ids::{ApprovalId, RunId};

crate::enum_text::impl_text_codec! {
    #[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    pub enum ApprovalDecision {
        Pending => "pending",
        Requested => "requested",
        Granted => "granted",
        Rejected => "rejected",
        Expired => "expired",
    }
    parse_error("Unknown ApprovalDecision: ");
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Approval {
    pub id: ApprovalId,
    pub run_id: RunId,
    pub stage_id: String,
    pub decision: ApprovalDecision,
    pub requested_at: DateTime<Utc>,
    pub decided_at: Option<DateTime<Utc>>,
    pub comment: Option<String>,
    pub expires_at: Option<DateTime<Utc>>,
}
