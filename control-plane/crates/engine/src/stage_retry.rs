// boundary-no-op: Retry preparation preserves caller admission, authority writes and transaction order.
use anyhow::Result;
use chrono::{DateTime, Utc};
use db::repos::{retry_stage_execution_authorities, stages};
use db::work_item::{WorkItem, WorkItemKind, WorkItemStatus};
use domain::ids::{AgentExecutionId, StageExecutionId};
use domain::retry_authority::{
    RetryAuthorityEntryKind, RetryAuthorityState, RetryStageExecutionAuthority,
};
use domain::run::RunStatus;
use domain::stage::{StageExecution, StageSettlementKind, StageStatus};

/// One frozen retry attempt; callers retain admission policy and transaction ordering.
pub(crate) struct PreparedStageRetry {
    pub(crate) stage: StageExecution,
    source_execution_id: Option<AgentExecutionId>,
    pub(crate) work_item_id: String,
    pub(crate) authority_id: String,
}

impl PreparedStageRetry {
    pub(crate) fn new<'a>(
        stage: &StageExecution,
        matching_stages: impl IntoIterator<Item = &'a StageExecution>,
        source_execution_id: Option<AgentExecutionId>,
        retry_reason: &str,
        work_prefix: &str,
        now: DateTime<Utc>,
    ) -> Self {
        let next_attempt_number = matching_stages
            .into_iter()
            .filter(|candidate| candidate.stage_id == stage.stage_id)
            .map(|candidate| candidate.attempt_number)
            .max()
            .unwrap_or(stage.attempt_number)
            + 1;
        let new_stage = StageExecution {
            id: domain::ids::StageExecutionId::new(),
            run_id: stage.run_id,
            stage_id: stage.stage_id.clone(),
            label: stage.label.clone(),
            status: if source_execution_id.is_some() {
                StageStatus::Running
            } else {
                StageStatus::Pending
            },
            iteration: stage.iteration,
            attempt_number: next_attempt_number,
            settlement_kind: None,
            started_at: now,
            completed_at: None,
            owner_agent: stage.owner_agent.clone(),
            provider: stage.provider.clone(),
            model: stage.model.clone(),
            stage_type: stage.stage_type.clone(),
            validation_failure_json: None,
            evidence_packet_json: None,
            recovery_snapshot_json: None,
            retry_reason: Some(retry_reason.to_owned()),
        };

        Self {
            work_item_id: source_execution_id.map_or_else(
                || new_stage.id.to_string(),
                |source| format!("{work_prefix}:{}:{source}", new_stage.id),
            ),
            authority_id: format!("p091-retry-authority:{}", new_stage.id),
            stage: new_stage,
            source_execution_id,
        }
    }

    pub(crate) fn bind_identity(&self, object: &mut serde_json::Map<String, serde_json::Value>) {
        for field in [
            "p058_claimed",
            "target_stage_execution_id",
            "source_stage_execution_id",
            "source_agent_execution_id",
            "source_work_item_id",
            "retry_authority_id",
        ] {
            object.remove(field);
        }
        object.insert(
            "run_id".into(),
            serde_json::json!(self.stage.run_id.to_string()),
        );
        object.insert("stage_id".into(), serde_json::json!(self.stage.stage_id));
        object.insert(
            "stage_execution_id".into(),
            serde_json::json!(self.stage.id.to_string()),
        );
        object.insert(
            "target_stage_execution_id".into(),
            serde_json::json!(self.stage.id.to_string()),
        );
        object.insert(
            "retry_authority_id".into(),
            serde_json::json!(self.authority_id),
        );
    }

    pub(crate) async fn start_targeted_tx(
        &self,
        tx: &mut db::writer::QueuedTransaction,
        source: StageExecutionId,
        journal_id: Option<&str>,
    ) -> Result<()> {
        stages::settle_tx(
            tx,
            source,
            StageSettlementKind::Skipped,
            self.stage.started_at,
        )
        .await?;
        stages::insert_tx(tx, &self.stage).await?;
        self.record_authority_tx(tx, journal_id).await
    }

    pub(crate) async fn record_authority_tx(
        &self,
        tx: &mut db::writer::QueuedTransaction,
        journal_id: Option<&str>,
    ) -> Result<()> {
        let now = self.stage.started_at;
        if let Some(source) = self.source_execution_id {
            let authority =
                retry_stage_execution_authorities::create_active_targeted_agent_retry_tx(
                    tx,
                    self.stage.run_id,
                    &self.stage.stage_id,
                    self.stage.id,
                    journal_id.map(str::to_owned),
                    None,
                    self.work_item_id.clone(),
                    Some(source.to_string()),
                    now,
                )
                .await?;
            debug_assert_eq!(authority.id, self.authority_id);
        } else {
            retry_stage_execution_authorities::supersede_active_for_stage_tx(
                tx,
                self.stage.run_id,
                &self.stage.stage_id,
                now,
                "superseded_by_new_retry",
            )
            .await?;
            retry_stage_execution_authorities::create_tx(
                tx,
                &RetryStageExecutionAuthority {
                    id: self.authority_id.clone(),
                    run_id: self.stage.run_id,
                    stage_id: self.stage.stage_id.clone(),
                    target_stage_execution_id: self.stage.id,
                    entry_kind: RetryAuthorityEntryKind::FullStageRetry,
                    source_command_journal_id: journal_id.map(str::to_owned),
                    source_retry_work_item_id: Some(self.work_item_id.clone()),
                    source_invoke_work_item_id: None,
                    source_agent_execution_id: None,
                    authority_state: RetryAuthorityState::Active,
                    created_at: now,
                    updated_at: now,
                    terminal_reason: None,
                },
            )
            .await?;
        }
        Ok(())
    }

    pub(crate) async fn mark_run_running_tx(
        &self,
        tx: &mut db::writer::QueuedTransaction,
    ) -> Result<()> {
        sqlx::query("UPDATE runs SET status = ?1, current_state = ?2 WHERE id = ?3")
            .bind(RunStatus::Running.to_string())
            .bind(self.stage.stage_id.as_str())
            .bind(self.stage.run_id.to_string())
            .execute(&mut ***tx)
            .await?;
        Ok(())
    }

    pub(crate) fn work_item(
        &self,
        kind: WorkItemKind,
        payload: &serde_json::Value,
    ) -> Result<WorkItem> {
        Ok(WorkItem {
            id: self.work_item_id.clone(),
            kind,
            payload_json: serde_json::to_string(payload)?,
            status: WorkItemStatus::Pending,
            run_id: Some(self.stage.run_id),
            stage_id: Some(self.stage.stage_id.clone()),
            created_at: self.stage.started_at,
            scheduled_at: self.stage.started_at,
            attempt_count: 0,
            last_error: None,
        })
    }
    pub(crate) fn advance_work_item(
        &self,
        source: StageExecutionId,
        reason: &str,
    ) -> Result<WorkItem> {
        self.work_item(
            WorkItemKind::AdvanceRun,
            &serde_json::json!({
                "schema_version": "advance_run_payload.v1",
                "run_id": self.stage.run_id.to_string(),
                "stage_id": self.stage.stage_id,
                "target_stage_execution_id": self.stage.id.to_string(),
                "retry_authority_id": self.authority_id,
                "source_stage_execution_id": source.to_string(),
                "source_work_item_id": self.work_item_id,
                "enqueue_reason": "retry_stage",
                "reason": reason,
            }),
        )
    }
}

/// Backend and provenance frozen together before a retry becomes durable.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct RetryProviderOverride {
    pub(crate) reason: &'static str,
    pub(crate) from_backend_profile_id: Option<String>,
    pub(crate) from_provider: String,
    pub(crate) backend_profile_id: String,
    pub(crate) provider: String,
    pub(crate) model: Option<String>,
    pub(crate) effort: Option<String>,
    pub(crate) max_turns: Option<i64>,
    pub(crate) temperature: Option<f64>,
    pub(crate) agent_id: Option<String>,
    pub(crate) output_contract: Option<String>,
    pub(crate) task_outputs: Option<Vec<String>>,
    pub(crate) declared_outputs: Option<serde_json::Value>,
    pub(crate) prompt: Option<String>,
}

#[derive(Clone, Copy)]
pub(crate) enum MissingBackendField {
    KeepSource,
    WriteNull,
}

impl RetryProviderOverride {
    pub(crate) fn new(
        reason: &'static str,
        source: &serde_json::Value,
        backend_profile_id: &str,
        provider: String,
        profile: &serde_json::Map<String, serde_json::Value>,
    ) -> Self {
        let string = |name| {
            profile
                .get(name)
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned)
        };
        Self {
            reason,
            from_backend_profile_id: source
                .get("backend_profile_id")
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned),
            from_provider: source
                .get("provider")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("unknown")
                .to_owned(),
            backend_profile_id: backend_profile_id.to_owned(),
            provider,
            model: string("model"),
            effort: string("effort"),
            max_turns: profile.get("max_turns").and_then(serde_json::Value::as_i64),
            temperature: profile
                .get("temperature")
                .and_then(serde_json::Value::as_f64),
            agent_id: None,
            output_contract: None,
            task_outputs: None,
            declared_outputs: None,
            prompt: None,
        }
    }

    pub(crate) fn apply_binding(
        &self,
        object: &mut serde_json::Map<String, serde_json::Value>,
        missing: MissingBackendField,
    ) {
        object.insert(
            "backend_profile_id".into(),
            serde_json::json!(self.backend_profile_id),
        );
        object.insert("provider".into(), serde_json::json!(self.provider));
        object.insert("model".into(), serde_json::json!(self.model));
        for (field, value) in [
            ("effort", serde_json::json!(self.effort)),
            ("max_turns", serde_json::json!(self.max_turns)),
            ("temperature", serde_json::json!(self.temperature)),
        ] {
            if !value.is_null() || matches!(missing, MissingBackendField::WriteNull) {
                object.insert(field.into(), value);
            }
        }
    }

    pub(crate) fn provenance(&self) -> serde_json::Value {
        serde_json::json!({
            "reason": self.reason,
            "from_backend_profile_id": self.from_backend_profile_id,
            "from_provider": self.from_provider,
            "to_backend_profile_id": self.backend_profile_id,
            "to_provider": self.provider,
        })
    }
}
