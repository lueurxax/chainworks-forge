use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use thiserror::Error;

use crate::ids::{RunId, StageExecutionId};

crate::enum_text::text_enums! {
    [#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)] #[serde(rename_all = "snake_case")]]
    [parse_error_auto("Unknown ");];
    pub enum RetryAuthorityEntryKind {
        FullStageRetry => "full_stage_retry", TargetedAgentRetry => "targeted_agent_retry",
        HistoricalOrphanRecovery => "historical_orphan_recovery",
    }
    pub enum RetryAuthorityState {
        Active => "active", Terminalized => "terminalized", Superseded => "superseded",
        RecoveredOrphan => "recovered_orphan", Invalid => "invalid",
    }
    pub enum AdvanceRunEnqueueReason {
        NormalAdvance => "normal_advance", RetryStage => "retry_stage", RetryRun => "retry_run",
        TargetedAgentRetry => "targeted_agent_retry", PostInvokeCompletion => "post_invoke_completion",
        PostInvokeFailure => "post_invoke_failure", StartupRecovery => "startup_recovery",
        AbandonedAdvanceRequeue => "abandoned_advance_requeue",
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RetryStageExecutionAuthority {
    pub id: String,
    pub run_id: RunId,
    pub stage_id: String,
    pub target_stage_execution_id: StageExecutionId,
    pub entry_kind: RetryAuthorityEntryKind,
    pub source_command_journal_id: Option<String>,
    pub source_retry_work_item_id: Option<String>,
    pub source_invoke_work_item_id: Option<String>,
    pub source_agent_execution_id: Option<String>,
    pub authority_state: RetryAuthorityState,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub terminal_reason: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RetryPayloadRecoveryEvent {
    pub idempotency_key: String,
    pub run_id: RunId,
    pub invoke_work_item_id: String,
    pub retry_authority_id: Option<String>,
    pub target_stage_execution_id: Option<StageExecutionId>,
    pub completed_agent_execution_id: Option<String>,
    pub reason_code: String,
    pub mode: String,
    pub repaired: bool,
    pub current_json: Value,
    pub provenance_json: Option<Value>,
    pub repaired_fields_json: Option<Value>,
    pub diagnostic_json: Option<Value>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

crate::enum_text::shared_items! {
    [#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]];
    pub struct AdvanceRunPayloadV1 {
        pub schema_version: Option<String>, pub run_id: RunId, pub stage_id: Option<String>,
        pub target_stage_execution_id: Option<StageExecutionId>, pub retry_authority_id: Option<String>,
        pub source_stage_execution_id: Option<StageExecutionId>, pub source_work_item_id: Option<String>,
        pub source_invoke_work_item_id: Option<String>, pub source_agent_execution_id: Option<String>,
        pub enqueue_reason: Option<AdvanceRunEnqueueReason>, pub reason: Option<String>,
    }
    #[serde(rename_all = "snake_case")]
    pub enum AdvanceRunTargetMode { LegacyRunScoped, TargetedRetry }
}

impl RetryPayloadRecoveryEvent {
    pub fn unknown_reason_code(&self) -> bool {
        !matches!(
            self.reason_code.as_str(),
            "retry_payload_stale_target_stage_repaired"
                | "retry_payload_source_provenance_ignored_for_target"
                | "valid_retry_invoke_completion_recovered"
                | "retry_authority_target_agent_stage_mismatch"
                | "retry_authority_missing_for_targeted_invoke"
        )
    }

    pub fn readback_json(&self) -> Value {
        serde_json::json!({
            "schema_version": "retry_payload_recovery_v1", "reason_code": self.reason_code,
            "mode": self.mode, "repaired": self.repaired, "current": self.current_json,
            "provenance": self.provenance_json.clone().unwrap_or(Value::Null),
            "repaired_fields": self.repaired_fields_json.clone().unwrap_or_else(|| serde_json::json!([])),
            "diagnostic": self.diagnostic_json.clone().unwrap_or_else(|| serde_json::json!({})),
            "unknown_reason_code": self.unknown_reason_code(),
            "recorded_at": self.updated_at.to_rfc3339(), "idempotency_key": self.idempotency_key,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TargetedRetryPayloadIdentity {
    pub run_id: RunId,
    pub stage_id: String,
    pub target_stage_execution_id: StageExecutionId,
    pub retry_authority_id: String,
    pub source_stage_execution_id: StageExecutionId,
    pub source_agent_execution_id: Option<String>,
    pub source_work_item_id: String,
    pub reason: String,
    pub journal_id: Option<String>,
}

pub fn sanitize_targeted_retry_invoke_payload(
    payload: &mut Value,
    identity: &TargetedRetryPayloadIdentity,
) -> Result<(), String> {
    let object = payload
        .as_object_mut()
        .ok_or_else(|| "targeted retry payload is not an object".to_string())?;
    for key in [
        "p058_claimed",
        "target_stage_execution_id",
        "source_stage_execution_id",
        "source_agent_execution_id",
        "source_work_item_id",
        "retry_authority_id",
    ] {
        object.remove(key);
    }
    let target_id = identity.target_stage_execution_id.to_string();
    for (k, v) in [
        ("run_id", identity.run_id.to_string()),
        ("stage_id", identity.stage_id.clone()),
        ("stage_execution_id", target_id.clone()),
        ("target_stage_execution_id", target_id.clone()),
        ("retry_authority_id", identity.retry_authority_id.clone()),
    ] {
        object.insert(k.into(), Value::String(v));
    }
    let mut targeted = serde_json::json!({
        "retry_authority_id": identity.retry_authority_id,
        "target_stage_execution_id": target_id,
        "source_stage_execution_id": identity.source_stage_execution_id.to_string(),
        "source_work_item_id": identity.source_work_item_id,
        "reason": identity.reason,
    });
    if let Some(map) = targeted.as_object_mut() {
        for (k, v) in [
            (
                "source_agent_execution_id",
                identity.source_agent_execution_id.as_deref(),
            ),
            ("journal_id", identity.journal_id.as_deref()),
        ] {
            if let Some(val) = v {
                map.insert(k.into(), Value::String(val.into()));
            }
        }
    }
    object.insert("targeted_retry".into(), targeted);
    Ok(())
}

#[derive(Clone, Debug, Error, PartialEq, Eq)]
pub enum AdvanceRunPayloadError {
    #[error("advance_run payload is not an object")]
    NotObject,
    #[error("advance_run payload is missing run_id")]
    MissingRunId,
    #[error("advance_run payload has invalid run_id")]
    InvalidRunId,
    #[error("advance_run payload has unsupported schema_version")]
    UnsupportedSchemaVersion,
    #[error("advance_run payload has invalid {field}")]
    InvalidId { field: &'static str },
    #[error("advance_run targeted retry payload is partial: {field} is missing")]
    MissingTargetField { field: &'static str },
    #[error("advance_run payload has invalid enqueue_reason")]
    InvalidEnqueueReason,
    #[error("advance_run payload has schema_version but no enqueue_reason")]
    MissingEnqueueReason,
    #[error("advance_run payload uses targeted fields for non-targeted enqueue_reason")]
    TargetedFieldsNotAllowed,
    #[error("advance_run payload lost target fields for retry-owned source work")]
    TargetLost,
    #[error("advance_run payload target is required for retry-linked source")]
    TargetRequired,
    #[error("advance_run post-invoke payload is missing {field}")]
    MissingPostInvokeField { field: &'static str },
    #[error("advance_run post-invoke source stage does not match target stage")]
    SourceTargetMismatch,
    #[error("advance_run enqueue_reason is invalid for this work item")]
    InvalidEntryKind,
}

impl AdvanceRunPayloadError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::NotObject => "advance_run_payload_malformed",
            Self::MissingRunId => "advance_run_payload_missing_run_id",
            Self::InvalidRunId => "advance_run_payload_invalid_run_id",
            Self::UnsupportedSchemaVersion => "advance_run_payload_unsupported_schema_version",
            Self::InvalidId {
                field: "target_stage_execution_id",
            } => "advance_run_payload_invalid_target_stage_execution_id",
            Self::InvalidId {
                field: "source_stage_execution_id",
            } => "advance_run_payload_invalid_source_stage_execution_id",
            Self::InvalidId { .. } => "advance_run_payload_invalid_id",
            Self::MissingTargetField { field: "stage_id" } => {
                "advance_run_payload_missing_stage_id"
            }
            Self::MissingTargetField {
                field: "retry_authority_id",
            } => "advance_run_payload_missing_retry_authority",
            Self::MissingTargetField {
                field: "target_stage_execution_id",
            } => "advance_run_payload_missing_target_for_authority",
            Self::MissingTargetField { .. } => "advance_run_payload_missing_target_field",
            Self::InvalidEnqueueReason => "advance_run_payload_invalid_enqueue_reason",
            Self::MissingEnqueueReason => "advance_run_payload_missing_enqueue_reason",
            Self::TargetedFieldsNotAllowed => {
                "advance_run_payload_target_not_allowed_for_normal_advance"
            }
            Self::TargetLost => "advance_run_payload_target_lost",
            Self::TargetRequired => "advance_run_payload_target_required",
            Self::MissingPostInvokeField {
                field: "source_invoke_work_item_id",
            } => "advance_run_payload_missing_source_invoke_work_item_id",
            Self::MissingPostInvokeField {
                field: "source_stage_execution_id",
            } => "advance_run_payload_missing_source_stage_execution_id",
            Self::MissingPostInvokeField { .. } => "advance_run_payload_missing_post_invoke_field",
            Self::SourceTargetMismatch => "advance_run_source_target_mismatch",
            Self::InvalidEntryKind => "advance_run_invalid_entry_kind",
        }
    }
}

impl AdvanceRunPayloadV1 {
    pub fn parse_json(raw: &str) -> Result<Self, AdvanceRunPayloadError> {
        let value: Value =
            serde_json::from_str(raw).map_err(|_| AdvanceRunPayloadError::NotObject)?;
        Self::parse_value(&value)
    }

    pub fn parse_value(value: &Value) -> Result<Self, AdvanceRunPayloadError> {
        let obj = value.as_object().ok_or(AdvanceRunPayloadError::NotObject)?;
        let opt = |k: &str| obj.get(k).and_then(Value::as_str).map(str::to_owned);
        let opt_uuid =
            |field: &'static str| -> Result<Option<StageExecutionId>, AdvanceRunPayloadError> {
                obj.get(field)
                    .and_then(Value::as_str)
                    .map(|raw| {
                        raw.parse::<StageExecutionId>()
                            .map_err(|_| AdvanceRunPayloadError::InvalidId { field })
                    })
                    .transpose()
            };
        let run_id = obj
            .get("run_id")
            .and_then(Value::as_str)
            .ok_or(AdvanceRunPayloadError::MissingRunId)?
            .parse::<RunId>()
            .map_err(|_| AdvanceRunPayloadError::InvalidRunId)?;
        let schema_version = opt("schema_version");
        if !matches!(
            schema_version.as_deref(),
            None | Some("advance_run_payload.v1")
        ) {
            return Err(AdvanceRunPayloadError::UnsupportedSchemaVersion);
        }
        let enqueue_reason = opt("enqueue_reason")
            .as_deref()
            .map(str::parse::<AdvanceRunEnqueueReason>)
            .transpose()
            .map_err(|_| AdvanceRunPayloadError::InvalidEnqueueReason)?;
        let payload = Self {
            schema_version,
            run_id,
            stage_id: opt("stage_id"),
            target_stage_execution_id: opt_uuid("target_stage_execution_id")?,
            retry_authority_id: opt("retry_authority_id"),
            source_stage_execution_id: opt_uuid("source_stage_execution_id")?,
            source_work_item_id: opt("source_work_item_id"),
            source_invoke_work_item_id: opt("source_invoke_work_item_id"),
            source_agent_execution_id: opt("source_agent_execution_id"),
            enqueue_reason,
            reason: opt("reason"),
        };
        payload.validate()?;
        Ok(payload)
    }

    pub fn target_mode(&self) -> AdvanceRunTargetMode {
        if self.target_stage_execution_id.is_some() {
            AdvanceRunTargetMode::TargetedRetry
        } else {
            AdvanceRunTargetMode::LegacyRunScoped
        }
    }

    pub fn validate(&self) -> Result<(), AdvanceRunPayloadError> {
        use AdvanceRunEnqueueReason::*;
        use AdvanceRunPayloadError as E;
        let is_empty = |v: &Option<String>| v.as_deref().unwrap_or_default().is_empty();

        if self.schema_version.is_some() && self.enqueue_reason.is_none() {
            return Err(E::MissingEnqueueReason);
        }
        if matches!(self.enqueue_reason, Some(TargetedAgentRetry)) {
            return Err(E::InvalidEntryKind);
        }
        let is_post_invoke = matches!(
            self.enqueue_reason,
            Some(PostInvokeCompletion | PostInvokeFailure)
        );
        let targeted_reason = is_post_invoke
            || matches!(
                self.enqueue_reason,
                Some(RetryStage | StartupRecovery | AbandonedAdvanceRequeue)
            );

        if self.target_stage_execution_id.is_some() {
            if !targeted_reason {
                return Err(E::TargetedFieldsNotAllowed);
            }
            if is_empty(&self.stage_id) {
                return Err(E::MissingTargetField { field: "stage_id" });
            }
            if is_empty(&self.retry_authority_id) {
                return Err(E::MissingTargetField {
                    field: "retry_authority_id",
                });
            }
            if is_post_invoke {
                if is_empty(&self.source_invoke_work_item_id) {
                    return Err(E::MissingPostInvokeField {
                        field: "source_invoke_work_item_id",
                    });
                }
                let src = self
                    .source_stage_execution_id
                    .ok_or(E::MissingPostInvokeField {
                        field: "source_stage_execution_id",
                    })?;
                if Some(src) != self.target_stage_execution_id {
                    return Err(E::SourceTargetMismatch);
                }
            }
            return Ok(());
        }

        if self.retry_authority_id.is_some()
            || self.source_stage_execution_id.is_some()
            || self.source_invoke_work_item_id.is_some()
            || self.source_agent_execution_id.is_some()
        {
            return Err(E::MissingTargetField {
                field: "target_stage_execution_id",
            });
        }
        if self.schema_version.is_some() && self.source_work_item_id.is_some() && targeted_reason {
            return Err(if self.stage_id.is_none() {
                E::TargetLost
            } else {
                E::TargetRequired
            });
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn v1(r: &str, t: &str, reason: &str) -> Value {
        json!({
            "schema_version": "advance_run_payload.v1", "run_id": r, "stage_id": "implement",
            "target_stage_execution_id": t, "retry_authority_id": "auth-1", "enqueue_reason": reason
        })
    }

    fn parse(v: &Value) -> Result<AdvanceRunPayloadV1, AdvanceRunPayloadError> {
        AdvanceRunPayloadV1::parse_value(v)
    }

    #[test]
    fn p092_targeted_retry_sanitizer_keeps_provenance_only_under_targeted_retry() {
        let (run_id, target, source) = (
            RunId::new(),
            StageExecutionId::new(),
            StageExecutionId::new(),
        );
        let mut payload = json!({
            "run_id": run_id.to_string(), "stage_id": "old",
            "stage_execution_id": source.to_string(), "target_stage_execution_id": source.to_string(),
            "retry_authority_id": "old-auth", "source_stage_execution_id": source.to_string(),
            "source_agent_execution_id": "old-agent", "source_work_item_id": "old-work",
            "p058_claimed": {"agent_execution_id": "old-agent"},
            "targeted_retry": {"source_agent_execution_id": "old-agent"}
        });
        let id = TargetedRetryPayloadIdentity {
            run_id,
            stage_id: "implement".into(),
            target_stage_execution_id: target,
            retry_authority_id: "auth-current".into(),
            source_stage_execution_id: source,
            source_agent_execution_id: Some("old-agent".into()),
            source_work_item_id: "old-work".into(),
            reason: "operator_targeted_retry".into(),
            journal_id: Some("journal-1".into()),
        };
        sanitize_targeted_retry_invoke_payload(&mut payload, &id).unwrap();
        assert_eq!(payload["stage_id"], "implement");
        assert_eq!(payload["stage_execution_id"], target.to_string());
        assert_eq!(payload["target_stage_execution_id"], target.to_string());
        assert_eq!(payload["retry_authority_id"], "auth-current");
        for k in [
            "p058_claimed",
            "source_stage_execution_id",
            "source_agent_execution_id",
            "source_work_item_id",
        ] {
            assert!(payload.get(k).is_none());
        }
        for (p, exp) in [
            (
                "/targeted_retry/source_stage_execution_id",
                source.to_string(),
            ),
            (
                "/targeted_retry/source_agent_execution_id",
                "old-agent".into(),
            ),
            ("/targeted_retry/source_work_item_id", "old-work".into()),
            ("/targeted_retry/journal_id", "journal-1".into()),
        ] {
            assert_eq!(payload.pointer(p), Some(&json!(exp)));
        }
    }

    #[test]
    fn run_scoped_advance_payload_remains_valid_for_legacy_work() {
        let run_id = RunId::new();
        let p = parse(&json!({"run_id": run_id.to_string(), "reason": "startup_catchup"})).unwrap();
        assert_eq!(
            (p.run_id, p.target_mode()),
            (run_id, AdvanceRunTargetMode::LegacyRunScoped)
        );
    }

    #[test]
    fn targeted_advance_payload_requires_full_authority_triplet() {
        let (r, t) = (
            RunId::new().to_string(),
            StageExecutionId::new().to_string(),
        );
        for field in ["retry_authority_id", "target_stage_execution_id"] {
            let mut v = v1(&r, &t, "retry_stage");
            v.as_object_mut().unwrap().remove(field);
            assert_eq!(
                parse(&v).unwrap_err(),
                AdvanceRunPayloadError::MissingTargetField { field }
            );
        }
        assert_eq!(
            parse(&v1(&r, &t, "retry_stage")).unwrap().target_mode(),
            AdvanceRunTargetMode::TargetedRetry
        );
    }

    #[test]
    fn targeted_advance_payload_rejects_invalid_matrix_rows() {
        use AdvanceRunPayloadError as E;
        let (r, t, o) = (
            RunId::new().to_string(),
            StageExecutionId::new().to_string(),
            StageExecutionId::new().to_string(),
        );
        let mut post_no_src = v1(&r, &t, "post_invoke_completion");
        post_no_src["source_invoke_work_item_id"] = json!("invoke-1");
        let mut post_mismatch = v1(&r, &t, "post_invoke_failure");
        post_mismatch["source_invoke_work_item_id"] = json!("invoke-1");
        post_mismatch["source_stage_execution_id"] = json!(o);
        for (payload, expected_err, expected_code) in [
            (
                v1(&r, &t, "normal_advance"),
                E::TargetedFieldsNotAllowed,
                "advance_run_payload_target_not_allowed_for_normal_advance",
            ),
            (
                v1(&r, &t, "targeted_agent_retry"),
                E::InvalidEntryKind,
                "advance_run_invalid_entry_kind",
            ),
            (
                json!({"schema_version": "advance_run_payload.v1", "run_id": r, "enqueue_reason": "targeted_agent_retry"}),
                E::InvalidEntryKind,
                "advance_run_invalid_entry_kind",
            ),
            (
                json!({"schema_version": "advance_run_payload.v1", "run_id": r, "reason": "retry_stage"}),
                E::MissingEnqueueReason,
                "advance_run_payload_missing_enqueue_reason",
            ),
            (
                v1(&r, &t, "post_invoke_completion"),
                E::MissingPostInvokeField {
                    field: "source_invoke_work_item_id",
                },
                "advance_run_payload_missing_source_invoke_work_item_id",
            ),
            (
                post_no_src,
                E::MissingPostInvokeField {
                    field: "source_stage_execution_id",
                },
                "advance_run_payload_missing_source_stage_execution_id",
            ),
            (
                post_mismatch,
                E::SourceTargetMismatch,
                "advance_run_source_target_mismatch",
            ),
            (
                json!({"schema_version": "advance_run_payload.v1", "run_id": r, "source_work_item_id": "advance-lost-target", "enqueue_reason": "retry_stage"}),
                E::TargetLost,
                "advance_run_payload_target_lost",
            ),
            (
                json!({"schema_version": "advance_run_payload.v1", "run_id": r, "stage_id": "implement", "source_work_item_id": "advance-source-only", "enqueue_reason": "retry_stage"}),
                E::TargetRequired,
                "advance_run_payload_target_required",
            ),
        ] {
            let err = parse(&payload).unwrap_err();
            assert_eq!((err.clone(), err.code()), (expected_err, expected_code));
        }
    }

    #[test]
    fn retry_payload_recovery_readback_marks_unknown_reason_codes() {
        let now = Utc::now();
        let rb = RetryPayloadRecoveryEvent {
            idempotency_key: "run-1:invoke-1".into(),
            invoke_work_item_id: "invoke-1".into(),
            retry_authority_id: Some("authority-1".into()),
            target_stage_execution_id: Some(StageExecutionId::new()),
            completed_agent_execution_id: Some("agent-1".into()),
            reason_code: "unexpected_new_reason".into(),
            mode: "diagnostic".into(),
            current_json: json!({"retry_authority_id": "authority-1"}),
            created_at: now,
            updated_at: now,
            ..Default::default()
        }
        .readback_json();
        assert_eq!(rb["schema_version"], "retry_payload_recovery_v1");
        assert_eq!(rb["unknown_reason_code"], true);
        assert_eq!(rb["current"]["retry_authority_id"], "authority-1");
    }
}

#[cfg(test)]
mod retry_run_compat_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn advance_retry_run_typed_payload_round_trips_as_legacy_run_scoped() {
        let run_id = RunId::new();
        let wire = json!({
            "schema_version": "advance_run_payload.v1",
            "run_id": run_id.to_string(),
            "enqueue_reason": "retry_run",
            "request_id": "public-request-preserved-by-the-work-item"
        });
        let payload = AdvanceRunPayloadV1::parse_value(&wire).unwrap();
        assert_eq!(payload.run_id, run_id);
        assert_eq!(payload.target_mode(), AdvanceRunTargetMode::LegacyRunScoped);
        let reason = payload.enqueue_reason.as_ref().unwrap();
        assert_eq!(reason.to_string(), "retry_run");
        assert_eq!(serde_json::to_value(reason).unwrap(), json!("retry_run"));
        let round_trip = serde_json::to_string(&payload).unwrap();
        assert_eq!(
            AdvanceRunPayloadV1::parse_json(&round_trip).unwrap(),
            payload
        );
    }

    #[test]
    fn advance_retry_run_rejects_target_and_authority_fields() {
        let run_id = RunId::new();
        let target = StageExecutionId::new();
        let cases = [
            (
                json!({"stage_id":"gate","target_stage_execution_id":target.to_string(),
                    "retry_authority_id":"not-an-admitted-targeted-authority"}),
                AdvanceRunPayloadError::TargetedFieldsNotAllowed,
            ),
            (
                json!({"target_stage_execution_id":target.to_string()}),
                AdvanceRunPayloadError::TargetedFieldsNotAllowed,
            ),
            (
                json!({"retry_authority_id":"not-an-admitted-targeted-authority"}),
                AdvanceRunPayloadError::MissingTargetField {
                    field: "target_stage_execution_id",
                },
            ),
            (
                json!({"source_stage_execution_id":target.to_string(),
                    "source_invoke_work_item_id":"untrusted-source"}),
                AdvanceRunPayloadError::MissingTargetField {
                    field: "target_stage_execution_id",
                },
            ),
        ];
        for (fields, expected) in cases {
            let mut wire = json!({"schema_version":"advance_run_payload.v1",
                "run_id":run_id.to_string(),"enqueue_reason":"retry_run"});
            wire.as_object_mut()
                .unwrap()
                .extend(fields.as_object().unwrap().clone());
            assert_eq!(
                AdvanceRunPayloadV1::parse_value(&wire).unwrap_err(),
                expected
            );
        }
    }

    #[test]
    fn advance_retry_run_rejects_unknown_reason_and_schema() {
        let run_id = RunId::new();
        for reason in ["retry_run_unknown", "RETRY_RUN", "RETRY_STAGE", ""] {
            let wire = json!({"schema_version":"advance_run_payload.v1",
                "run_id":run_id.to_string(),"enqueue_reason":reason});
            assert_eq!(
                AdvanceRunPayloadV1::parse_value(&wire).unwrap_err(),
                AdvanceRunPayloadError::InvalidEnqueueReason,
                "unexpected acceptance of reason {reason:?}"
            );
        }
        let unsupported = json!({"schema_version":"advance_run_payload.v2",
            "run_id":run_id.to_string(),"enqueue_reason":"retry_run"});
        assert_eq!(
            AdvanceRunPayloadV1::parse_value(&unsupported).unwrap_err(),
            AdvanceRunPayloadError::UnsupportedSchemaVersion
        );
        let missing = json!({"schema_version":"advance_run_payload.v1",
            "run_id":run_id.to_string()});
        assert_eq!(
            AdvanceRunPayloadV1::parse_value(&missing).unwrap_err(),
            AdvanceRunPayloadError::MissingEnqueueReason
        );
    }
}
