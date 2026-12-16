use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::ids::{AgentExecutionId, RunId, StageExecutionId};

crate::enum_text::impl_text_codec! {
    #[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    pub enum RetryInstructionScopeKind {
        FullStageRetry => "full_stage_retry",
        TargetedRetry => "targeted_retry",
        TargetedRetryFallbackFullStage => "targeted_retry_fallback_full_stage",
    }
    test_pairs(ALL);
    parse_error("unknown retry instruction scope kind: ");
}

crate::enum_text::impl_text_codec! {
    #[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    pub enum RetryInstructionDeliveryStatus {
        Pending => "pending",
        Delivered => "delivered",
        Failed => "failed",
    }
    test_pairs(ALL);
    parse_error("unknown retry instruction delivery status: ");
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RetryOperatorInstructionBinding {
    pub binding_id: String,
    pub journal_id: String,
    pub run_id: RunId,
    pub stage_id: String,
    pub source_stage_execution_id: StageExecutionId,
    pub retry_stage_execution_id: StageExecutionId,
    pub retry_attempt_number: i64,
    pub target_agent_execution_id: Option<AgentExecutionId>,
    pub scope_kind: RetryInstructionScopeKind,
    pub instruction_text: String,
    pub instruction_sha256: String,
    pub created_by_principal_id: String,
    pub created_by_principal_class: String,
    pub created_at: DateTime<Utc>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RetryOperatorInstructionDelivery {
    pub delivery_id: String,
    pub binding_id: String,
    pub work_item_id: Option<String>,
    pub agent_execution_id: Option<AgentExecutionId>,
    pub status: RetryInstructionDeliveryStatus,
    pub failure_reason: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub delivered_at: Option<DateTime<Utc>>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct OperatorRetryInstructionPayload {
    pub binding_id: String,
    pub journal_id: String,
    pub scope_kind: RetryInstructionScopeKind,
    pub instruction: String,
    pub instruction_sha256: String,
}

#[derive(Clone, Debug)]
pub struct RetryInstructionBindingInput {
    pub journal_id: String,
    pub run_id: RunId,
    pub stage_id: String,
    pub source_stage_execution_id: StageExecutionId,
    pub retry_stage_execution_id: StageExecutionId,
    pub retry_attempt_number: i64,
    pub target_agent_execution_id: Option<AgentExecutionId>,
    pub scope_kind: RetryInstructionScopeKind,
    pub instruction_text: String,
    pub created_by_principal_id: String,
    pub created_by_principal_class: String,
}

pub fn validate_operator_instruction(raw: &str) -> Result<String, OperatorInstructionError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(OperatorInstructionError::Empty);
    }
    if trimmed.len() > 2000 {
        return Err(OperatorInstructionError::TooLong(trimmed.len()));
    }
    if let Some((position, ch)) = trimmed
        .chars()
        .enumerate()
        .find(|&(_, ch)| ch.is_ascii_control() && ch != '\t' && ch != '\n')
    {
        return Err(OperatorInstructionError::ForbiddenControl { position, ch });
    }
    Ok(trimmed.to_string())
}

#[derive(Debug, Clone, thiserror::Error)]
pub enum OperatorInstructionError {
    #[error("operator instruction is empty after trim")]
    Empty,
    #[error("operator instruction is {0} chars after trim (max 2000)")]
    TooLong(usize),
    #[error("operator instruction contains forbidden control character U+{:04X} at position {position}", *ch as u32)]
    ForbiddenControl { position: usize, ch: char },
}

pub fn instruction_sha256(text: &str) -> String {
    format!("{:x}", Sha256::digest(text.as_bytes()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use OperatorInstructionError as E;
    fn val(s: &str) -> Result<String, E> {
        validate_operator_instruction(s)
    }

    #[test]
    fn validate_trims_and_accepts_normal_text() {
        assert_eq!(
            val("  Focus on the GraphQL slice.  ").unwrap(),
            "Focus on the GraphQL slice."
        );
    }
    #[test]
    fn validate_allows_tab_and_newline() {
        assert!(val("line one\n\tline two").is_ok());
    }
    #[test]
    fn validate_rejects_empty_after_trim() {
        assert!(matches!(val("   "), Err(E::Empty)));
    }
    #[test]
    fn validate_rejects_over_2000_chars() {
        assert!(matches!(val(&"a".repeat(2001)), Err(E::TooLong(2001))));
    }
    #[test]
    fn validate_accepts_exactly_2000_chars() {
        assert!(val(&"a".repeat(2000)).is_ok());
    }
    #[test]
    fn validate_rejects_null_byte() {
        assert!(matches!(
            val("hello\0world"),
            Err(E::ForbiddenControl { .. })
        ));
    }
    #[test]
    fn validate_rejects_bell_character() {
        assert!(matches!(
            val("hello\x07world"),
            Err(E::ForbiddenControl { position: 5, .. })
        ));
    }
    #[test]
    fn instruction_sha256_is_deterministic() {
        let a = instruction_sha256("Focus on GraphQL");
        assert_eq!((&a, a.len()), (&instruction_sha256("Focus on GraphQL"), 64));
    }
    #[test]
    fn instruction_sha256_changes_with_content() {
        assert_ne!(
            instruction_sha256("Focus on GraphQL"),
            instruction_sha256("Focus on MCP readback")
        );
    }
    #[test]
    fn scope_kind_roundtrip() {
        for (k, _) in RetryInstructionScopeKind::ALL {
            assert_eq!(
                k.to_string().parse::<RetryInstructionScopeKind>().unwrap(),
                *k
            );
        }
    }
    #[test]
    fn delivery_status_roundtrip() {
        for (s, _) in RetryInstructionDeliveryStatus::ALL {
            assert_eq!(
                s.to_string()
                    .parse::<RetryInstructionDeliveryStatus>()
                    .unwrap(),
                *s
            );
        }
    }
}
