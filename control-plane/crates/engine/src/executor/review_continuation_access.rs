use super::*;

/// A P086 attach can restore the old session before any new prompt. Use the
/// original durable code-writer identity for admission without changing the ACP
/// request's execution ownership, which belongs to the continuation worker.
impl BackgroundExecutor {
    pub(super) async fn hold_continuation_for_source_access(
        &self,
        run: &domain::run::Run,
        continuation: &domain::continuation::ContinuationRecord,
        stage: &str,
        provider: &str,
        model: Option<&str>,
        worktree_root: Option<&str>,
    ) -> Result<bool> {
        use db::repos::review_source_access::{
            admit_provider_continuation_with_worktree, Recipient,
        };
        let recipient = Recipient::Agent {
            run_id: run.id,
            stage_execution_id: continuation.stage_execution_id.clone(),
            role_id: "code_writer".into(),
            agent_execution_id: continuation.agent_execution_id.clone(),
        };
        let started = Instant::now();
        if admit_provider_continuation_with_worktree(&self.pool, &recipient, worktree_root)
            .await
            .is_ok()
        {
            return Ok(false);
        }
        crate::review_context_handoff::observe_package_phase(
            &self.pool,
            run.id,
            &continuation.stage_execution_id,
            "authorization",
            started.elapsed().as_millis() as u64,
            Some("required_source_access_denied"),
        )
        .await?;
        Box::pin(self.settle_p086_continuation_with_materialized_artifacts(
            ContinuationEvidence {
                run, stage_id: stage, provider, model, continuation,
                worktree_root: Some(run.worktree_root.as_deref().unwrap_or(&run.workspace_root)),
            },
            "failed",
            Some("input_context_preflight_failed: required_source_access_denied"),
            None,
            None,
        ))
        .await?;
        Ok(true)
    }
}
