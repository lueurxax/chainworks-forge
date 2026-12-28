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
        let Err(error) =
            admit_provider_continuation_with_worktree(&self.pool, &recipient, worktree_root).await
        else {
            return Ok(false);
        };
        // An unanswered check still holds this continuation. It is not a
        // denial, so it neither blocks the stage nor records one.
        let reason = if crate::review_source_check::undecided(&error).is_some() {
            "input_context_preflight_failed: review_source_check_unavailable"
        } else {
            crate::review_context_handoff::observe_package_phase(
                &self.pool,
                run.id,
                &continuation.stage_execution_id,
                "authorization",
                started.elapsed().as_millis() as u64,
                Some("required_source_access_denied"),
            )
            .await?;
            "input_context_preflight_failed: required_source_access_denied"
        };
        Box::pin(self.settle_p086_continuation_with_materialized_artifacts(
            run,
            stage,
            provider,
            model.map(str::to_owned),
            continuation,
            "failed",
            Some(reason),
            None,
            Some(run.worktree_root.as_deref().unwrap_or(&run.workspace_root)),
            None,
        ))
        .await?;
        Ok(true)
    }
}
