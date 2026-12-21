//! Direct PostgreSQL execution handle. Opening is read-only and requires the
//! original deployment identity. Never create an owner during restart.
use super::{
    authority, backup, direct,
    reader::{Cancellations, Generations, Reader},
    Store,
};
use crate::repos::provider_sessions::{self, IdentityHoldSummary, ProviderCancellationIntent};
use crate::review_storage::{accepted_list, search};
use crate::{
    repos::work_items::{AdvanceAttemptFinish, PreparedAdvanceClaim},
    writer::owner::AdvanceClaims,
};
use crate::{
    repos::{
        approvals, projections, review_source_access as access, runs::postgres as runs, stages,
    },
    work_item::WorkItem,
};
use access::{AuthorizationReceipt, PolicyRule, Recipient, SourceProvenance};
use anyhow::{ensure, Context, Result};
use authority::{advance, advance_lifecycle, queue};
use domain::session::{SessionEvent, SessionGeneration, SessionGenerationStatus};
use domain::{ids::RunId, run::Run};
use sqlx::PgPool;
use std::{
    path::Path,
    sync::Arc,
};

#[derive(Clone)]
pub struct Execution {
    pub(super) store: Arc<Store>,
}

pub enum AdvanceBatch {
    Claimed(Vec<PreparedAdvanceClaim>),
    OtherCoordinatorPending,
    Empty,
    Stopped,
}

impl Execution {
    pub async fn admission(&self) -> Result<search::admission::Admission> {
        search::admission::read_owned(&self.store).await
    }

    pub async fn disable_admission(
        &self,
        expected: i64,
        target: search::admission::Target,
    ) -> Result<bool> {
        authority::native::policy::admission(
            None, &self.store, expected, search::admission::Change::Disable(target),
        ).await
    }

    pub async fn maintain_publications(
        &self,
        session: &crate::review_storage::backend::BackupSession,
    ) -> Result<crate::review_storage::lifecycle::StepReport> {
        crate::review_storage::lifecycle::step_postgres(&self.store, session).await
    }

    pub async fn start_run(
        &self,
        command: &crate::repos::runs::Start<'_>,
    ) -> Result<crate::repos::scheduler::RefreshQueueSummariesResult> {
        authority::native::start::execute(&self.store, command).await
    }

    pub async fn create_idea(&self, command: &crate::repos::ideas::Creation<'_>) -> Result<()> {
        authority::native::idea::create(&self.store, command).await
    }

    pub async fn visible_ideas(
        &self,
        id: Option<domain::ids::IdeaId>,
        include_archived: bool,
        principal: &str,
        permits: impl Fn(RunId) -> bool,
    ) -> Result<Vec<domain::idea::Idea>> {
        crate::repos::review_source_access::ideas::postgres::read(
            &self.store,
            id,
            include_archived,
            principal,
            &permits,
        )
        .await
    }

    pub async fn reconcile_approval(
        &self,
        caller: &domain::commands::CallerContext,
        command: &domain::commands::ResolveApprovalCmd,
    ) -> Result<Option<crate::repos::command_journal::RestoredApproval>> {
        ensure!(caller.principal_class == domain::commands::PrincipalClass::Operator
            && !caller.principal_id.is_empty(), "operator_required");
        let store = &self.store;
        let _admission = store.publication_read().await;
        authority::native::require_confirmed(store)?;
        let owner = backup::native::Owner::new(&store.id, &store.digest)?;
        let image = Self::verified_image(&store.pg, &owner, None).await?;
        backup::native::operator::reconcile(&image.tables["publication_guards"], caller, command)
    }

    pub async fn reconcile_retry(
        &self,
        caller: &domain::commands::CallerContext,
        command: &domain::commands::RetryStageCmd,
    ) -> Result<Option<crate::repos::command_journal::RestoredRetry>> {
        ensure!(caller.principal_class == domain::commands::PrincipalClass::Operator
            && !caller.principal_id.is_empty(), "operator_required");
        let store = &self.store;
        let _admission = store.publication_read().await;
        authority::native::require_confirmed(store)?;
        let owner = backup::native::Owner::new(&store.id, &store.digest)?;
        let image = Self::verified_image(&store.pg, &owner, None).await?;
        backup::native::retries::reconcile(&image.tables["publication_guards"], caller, command)
    }

    pub async fn retry_manual(&self,retry:&crate::repos::command_journal::ManualRetry<'_>)
        -> Result<crate::repos::command_journal::Retried>
    {
        tokio::time::timeout(crate::review_storage::REMOTE_DEADLINE,
            authority::native::manual_retry::execute(&self.store,retry,false)).await
            .context("retry_commit_unknown")?
    }

    pub async fn grant_manual(
        &self,
        grant: &crate::repos::command_journal::ApprovalGrant<'_>,
    ) -> Result<crate::repos::command_journal::Granted> {
        tokio::time::timeout(crate::review_storage::REMOTE_DEADLINE,
            authority::native::grant::execute(&self.store,grant,false))
            .await.context("approval_commit_unknown")?
    }

    /// Rotate to a new controller. Observations from a prior boot cannot
    /// be converted to live provider capabilities.
    pub async fn start_source_controller(
        &self,
        identity: crate::repos::execution_source_scopes::ProcessIdentity,
    ) -> Result<crate::repos::execution_source_scopes::ScopeController> {
        crate::repos::execution_source_scopes::ScopeController::for_owner(
            self.store.clone(), identity,
        ).await
    }

    pub async fn start_source_recovery(
        &self,
        identity: crate::repos::execution_source_scopes::ProcessIdentity,
    ) -> Result<crate::repos::execution_source_scopes::SourceRecovery> {
        crate::repos::execution_source_scopes::SourceRecovery::start(self.store.clone(), identity)
            .await
    }

    pub async fn append_audit(
        &self,
        entry: &crate::repos::audit_log::AuditEntry<'_>,
    ) -> Result<()> {
        let tx = authority::native::standalone(&self.store).await?;
        crate::repos::audit_log::postgres::append(tx, entry, false).await
    }

    pub async fn prune_audit(&self) -> Result<u64> {
        let started = std::time::Instant::now();
        let tx = authority::native::standalone(&self.store).await?;
        crate::repos::audit_log::postgres::prune(tx, false, started).await
    }

    pub async fn checkpoint_audit(&self) -> Result<bool> {
        let tx = authority::native::standalone(&self.store).await?;
        crate::repos::audit_log::postgres::checkpoint(tx, 1, false).await
    }

    pub async fn audit_health(&self) -> Result<crate::repos::audit_log::AuditLogHealthSnapshot> {
        crate::repos::audit_log::postgres::health(&self.store).await
    }

    /// Publish ordinary progress only when the complete versioned projection
    /// can commit atomically. Never overwrite an unacknowledged checkpoint.
    pub async fn publish_running_progress(&self, run: RunId) -> Result<i64> {
        let _permit = super::progress::transition_permit(&self.store, run).await?;
        let mut tx = authority::native::standalone(&self.store).await?;
        let key = run.to_string();
        let (revision, status, _, _) = super::progress::record_revision(
            &mut tx.pg,
            &self.store,
            &key,
            self.store.execution_confirmed(),
            None,
        )
        .await?;
        ensure!(status == "running", "ordinary_projection_not_running");
        let saved =
            authority::native::transition::readback::ordinary(tx, vec![(key, revision)], false)
                .await?;
        ensure!(saved.len() == 1, "ordinary_projection_unavailable");
        Ok(revision)
    }

    /// Rebuild the versioned projection without consuming a progress revision.
    /// A file-backed run needs the enriched projection/export pipeline.
    pub async fn rebuild_startup(&self, run: RunId) -> Result<bool> {
        let tx = authority::native::standalone(&self.store).await?;
        authority::native::transition::readback::rebuild(tx, run, false).await
    }

    pub async fn enqueue_invoke(&self, item: &crate::work_item::WorkItem) -> Result<()> {
        let tx = authority::native::standalone(&self.store).await?;
        authority::native::enqueue::commit(tx, item, false).await
    }

    pub async fn claim_invoke(
        &self,
        item: &crate::work_item::WorkItem,
        payload: &str,
        now: chrono::DateTime<chrono::Utc>,
        start: Option<&crate::repos::work_items::InvokeStart>,
    ) -> Result<bool> {
        let tx = authority::native::standalone(&self.store).await?;
        authority::native::claim::invoke(tx, item, payload, now, start, false).await
    }

    /// Requeue only an owned invocation known to have failed before settlement.
    pub async fn retry_invoke_before_settlement(
        &self,
        item: &str,
        execution: domain::ids::AgentExecutionId,
        now: chrono::DateTime<chrono::Utc>,
        error: &str,
    ) -> Result<bool> {
        let tx = authority::native::standalone(&self.store).await?;
        authority::native::retry::invoke(tx, item, now, error, execution, false).await
    }

    pub async fn bind_claimed_session(
        &self,
        claim: &domain::artifact_contracts::ArtifactSourceGenerationClaimKey,
        previous: Option<&str>,
        session: Option<&crate::repos::artifact_contracts::ClaimedSession<'_>>,
    ) -> Result<()> {
        let binding =
            crate::repos::artifact_contracts::session::Binding::new(claim, previous, session);
        binding
            .commit(authority::native::standalone(&self.store).await?, false)
            .await
    }

    /// Persist the immutable private response for this exact running lease.
    pub async fn submit_response(
        &self,
        item: &WorkItem,
        grant: &AuthorizationReceipt,
        request: &crate::repos::workflow_outputs::CommitOutputs<'_>,
    ) -> Result<()> {
        crate::repos::workflow_outputs::response::Response {
            store: &self.store, item, grant,
        }.submit(request).await
    }

    /// The caller has validated the result. Recheck the attempt and its
    /// P113 graph on the same transaction that publishes the continuation.
    pub async fn publish_response(
        &self,
        item: &WorkItem,
        grant: &AuthorizationReceipt,
        request: &crate::repos::workflow_outputs::CommitOutputs<'_>,
        terminal: crate::repos::workflow_outputs::native::Settlement,
    ) -> Result<()> {
        crate::repos::workflow_outputs::response::Response {
            store: &self.store, item, grant,
        }.publish(request, terminal).await
    }

    pub async fn pin_workflow_inputs(
        &self,
        run: RunId,
        item: &str,
        execution: domain::ids::AgentExecutionId,
    ) -> Result<i64> {
        authority::native::pin::direct(&self.store, run, item, execution).await
    }

    /// Provision an explicitly new namespace. Never adopt an existing store,
    /// retry a lost installation as a new one, or enable admission here.
    pub async fn initialize(pg: &PgPool, owner: &backup::native::Owner) -> Result<()> {
        ensure!(
            owner == &backup::native::Owner::fresh(owner.id().parse()?)?,
            "invalid_fresh_owner"
        );
        let mut tx = pg.begin().await?;
        backup::lock(&mut tx, owner.id()).await?;
        super::connection::require_revision(&mut tx).await?;
        sqlx::query("SET LOCAL synchronous_commit=on")
            .execute(&mut *tx)
            .await?;
        sqlx::query("INSERT INTO public.session_stores(store_id,import_sha256) VALUES ($1,$2)")
            .bind(owner.id())
            .bind(owner.digest())
            .execute(&mut *tx)
            .await?;
        sqlx::query(
            "INSERT INTO public.execution_frontiers(store_id,applied_seq,token) VALUES ($1,1,$2)",
        )
        .bind(owner.id())
        .bind(uuid::Uuid::new_v4().simple().to_string())
        .execute(&mut *tx)
        .await?;
        crate::repos::rollout_contract_checks::verify_initial_p083_installation(
            &mut tx, owner.id(),
        ).await?;
        let admission = search::admission::initial();
        sqlx::query(
            "INSERT INTO public.publication_guards(store_id,relation,identity,facts)
            VALUES($1,'control_review_storage_admission','1',$2::JSONB)",
        )
        .bind(owner.id())
        .bind(admission.to_string())
        .execute(&mut *tx)
        .await?;
        // Bootstrap only a newly inserted owner. A restart or restore must
        // never turn a missing admission or policy into a default.
        super::relational::initialize(&mut tx, owner.id()).await?;
        tx.commit()
            .await
            .context("execution_creation_outcome_unknown")
    }

    /// Called only with a provisioned, authenticated runtime pool. A lost
    /// owner, unconfirmed frontier or mismatched P113 graph blocks startup.
    pub async fn open(pg: PgPool, owner: &backup::native::Owner, objects: &Path) -> Result<Self> {
        let owner = Self::verified(pg,owner,objects).await?;
        owner.recover_pending_progress().await?;
        Ok(owner)
    }

    pub async fn inspect(pg:PgPool, id: uuid::Uuid, objects:&Path) -> Result<Self> {
        let ro:String = sqlx::query_scalar("SHOW default_transaction_read_only").fetch_one(&pg).await?;
        ensure!(ro=="on","administrative_read_only_required");
        Self::verified(pg,&backup::native::Owner::fresh(id)?,objects).await
    }

    pub(super) async fn verified(pg:PgPool, owner:&backup::native::Owner, objects:&Path) -> Result<Self> {
        ensure!(objects.is_absolute(), "invalid_execution_objects");
        super::connection::require_revision(&mut *pg.acquire().await?).await?;
        let image = Self::verified_image(&pg, owner, Some(objects)).await?;
        crate::review_storage::recovery::cold::verify_objects(&image, objects).await?;
        let seq=image.tables["execution_frontiers"][0]["applied_seq"]
            .as_i64().context("missing_execution_frontier")?;
        let store = Store::new(
            pg,
            owner.id().into(),
            owner.digest().into(),
            format!("{}:{}", owner.id(), uuid::Uuid::new_v4()),
            objects.join("review-bodies"),
            Some(objects.to_owned()),
        );
        store.authority.install_frontier(seq, image.frontier().1.clone());
        Ok(Self { store })
    }

    /// Recovery happens before the new handle can claim work. Rebuild a
    /// pending projection and advance only the revision observed on import.
    /// A concurrent replacement or missing export prevents admission.
    async fn recover_pending_progress(&self) -> Result<()> {
        let store = &self.store;
        let pending: Vec<(String, i64, String, Option<String>, Option<String>)> =
            sqlx::query_as(
                "SELECT run_id,revision,run_status,current_state,completed_at
                 FROM public.run_progress WHERE store_id=$1 AND applied_revision<revision
                 ORDER BY run_id",
            )
            .bind(&store.id)
            .fetch_all(&store.pg)
            .await?;
        for (key, revision, status, state, completed) in pending {
            let _permit = super::progress::transition_permit(store, key.parse()?).await?;
            let mut tx = authority::native::standalone(store).await?;
            crate::repos::review_source_access::search_postgres::bound_policy(
                &mut tx.pg, store, store.execution_confirmed(), &key,
            ).await?;
            let expected = super::progress::Checkpoint {
                status: &status, state: state.as_deref(), completed_at: completed.as_deref(),
            };
            let delivered = authority::native::transition::readback::redeliver(
                tx, &key, revision, &expected, false,
            ).await?;
            ensure!(delivered, "cold_progress_delivery_required");
        }
        Ok(())
    }

    /// Retain independently of the archive. A later policy, command, receipt
    /// or provider mutation invalidates a recovery using an older image.
    pub async fn recovery_witness(
        &self,
    ) -> Result<crate::review_storage::recovery::cold::RecoveryWitness> {
        let store = &self.store;
        let _admission = store.publication_read().await;
        authority::native::require_confirmed(store)?;
        let owner = backup::native::Owner::new(&store.id, &store.digest)?;
        let image = Self::verified_image(&store.pg, &owner, None).await?;
        crate::review_storage::recovery::cold::RecoveryWitness::from_image(&image)
    }

    async fn verified_image(
        pg: &PgPool,
        owner: &backup::native::Owner,
        objects: Option<&Path>,
    ) -> Result<backup::Snapshot> {
        let mut pin = backup::ExecutionPin::acquire(pg, owner.id()).await?;
        let mut tx = pin.read().await?;
        let image = backup::native::check_live(&mut tx, owner, objects).await?;
        tx.commit().await?;
        pin.confirm().await?;
        pin.release().await?;
        Ok(image)
    }

    /// Revalidate the full PostgreSQL owner before serving the first request.
    pub async fn verify_startup(pool: &sqlx::PgPool) -> Result<()> {
        let store = super::get(pool).context("missing_execution_owner")?;
        let owner = backup::native::Owner::new(&store.id, &store.digest)?;
        let _admission = store.publication_read().await;
        authority::native::require_confirmed(&store)?;
        let image = Self::verified_image(&store.pg, &owner, store.object_root.as_deref()).await?;
        ensure!(
            image.frontier() == &(store.execution_confirmed(),store.execution_token()),
            "execution_frontier_changed"
        );
        Ok(())
    }

    pub async fn record_clock_baseline(
        &self, boot: &str, monotonic_ms: i64, at: chrono::DateTime<chrono::Utc>,
    ) -> Result<(String, i64)> {
        super::clock::append(&self.store, boot, monotonic_ms, at).await
    }

    pub async fn current_clock_baseline(&self) -> Result<Option<String>> {
        super::clock::latest(&self.store).await
    }

    pub async fn generation(&self, id: &str) -> Result<Option<SessionGeneration>> {
        Ok(Reader::begin(&self.store)
            .await?
            .generations(Generations::Id(id))
            .await?
            .pop())
    }

    pub async fn active_generation(&self, lineage: &str) -> Result<Option<SessionGeneration>> {
        Ok(Reader::begin(&self.store)
            .await?
            .generations(Generations::Active(lineage))
            .await?
            .pop())
    }

    pub async fn unassigned_cancellations(&self) -> Result<Vec<ProviderCancellationIntent>> {
        Reader::begin(&self.store)
            .await?
            .intents(Cancellations::Unassigned)
            .await
    }

    pub async fn identity_holds(&self, run: &str) -> Result<Vec<IdentityHoldSummary>> {
        Reader::begin(&self.store).await?.holds(run).await
    }

    pub async fn hold_identity_ambiguous(&self, provider: &str, epoch: i64) -> Result<bool> {
        direct::write_owned(
            &self.store,
            provider_sessions::hold_mutations(provider, epoch),
        )
        .await
    }

    pub async fn finish_generation(
        &self,
        event: &SessionEvent,
        status: SessionGenerationStatus,
        reason: &str,
    ) -> Result<bool> {
        ensure!(
            status != SessionGenerationStatus::Active,
            "invalid_terminal_generation"
        );
        direct::write_owned(&self.store, super::close_generation(event, status, reason)).await
    }

    pub async fn accepted_list(
        &self,
        recipient: &Recipient,
        request: &accepted_list::ListRequest,
    ) -> Result<accepted_list::ListPage> {
        accepted_list::list_owned(&self.store, recipient, request).await
    }

    pub async fn pending_search_events(&self) -> Result<Vec<i64>> {
        search::owner::pending(&self.store).await
    }

    pub async fn project_search(&self, event: i64) -> Result<i64> {
        search::owner::project_owned(&self.store, event).await
    }

    pub async fn search_checkpoint(&self) -> Result<i64> {
        search::owner::checkpoint(&self.store).await
    }

    /// The caller supplies the currently admitted revision. Both the
    /// preflight and final page barrier require that exact enabled grant.
    pub async fn search(
        &self,
        recipient: &Recipient,
        request: &search::SearchRequest,
        expected_revision: i64,
    ) -> Result<search::SearchPage> {
        search::search_owned(&self.store, recipient, request, expected_revision).await
    }

    pub async fn run(&self, id: RunId) -> Result<Option<Run>> {
        runs::find_by_id(&self.store, id).await
    }

    pub async fn transport_snapshot(
        &self,
        id: RunId,
    ) -> Result<crate::repos::runs::TransportSnapshot> {
        runs::transport_snapshot(&self.store, id).await
    }

    pub async fn run_metadata(
        &self,
        ids: &[&str],
        operator: bool,
    ) -> Result<Vec<crate::repos::runs::Metadata>> {
        Reader::begin(&self.store).await?.run_metadata(ids, operator).await
    }

    pub async fn completion_receipts(
        &self,
        run: RunId,
        canonical: bool,
    ) -> Result<Vec<domain::code_writer_completion::CodeWriterCompletionReceiptReadback>> {
        Reader::begin(&self.store).await?.completion_receipts(&run.to_string(), canonical).await
    }

    pub async fn retry_authorities(
        &self,
        id: RunId,
    ) -> Result<Vec<domain::retry_authority::RetryStageExecutionAuthority>> {
        use crate::repos::retry_stage_execution_authorities::postgres;
        postgres::read(&self.store, postgres::Filter::Run(id.to_string())).await
    }

    pub async fn active_runs(&self) -> Result<Vec<Run>> {
        runs::list_active(&self.store).await
    }

    pub async fn stage_activity(
        &self, run: RunId, stage: domain::ids::StageExecutionId,
    ) -> Result<crate::repos::agent_executions::Attempts> {
        use crate::repos::agent_executions::postgres::{read, Filter};
        read(&self.store, Filter::Activity(run, stage), true).await
    }

    pub async fn stages(&self, run: RunId) -> Result<Vec<domain::stage::StageExecution>> {
        stages::postgres::list_by_run(&self.store, run).await
    }

    pub async fn approvals(&self, run: RunId) -> Result<Vec<domain::approval::Approval>> {
        approvals::postgres::by_run(&self.store, run).await
    }

    pub async fn artifacts(&self, run: RunId) -> Result<Vec<projections::ArtifactIndexRow>> {
        projections::artifact_readback::list(&self.store, &run.to_string()).await
    }

    pub async fn reports(&self, run: RunId) -> Result<Vec<projections::ReportIndexRow>> {
        projections::artifact_readback::reports(&self.store, &run.to_string()).await
    }

    pub async fn run_projection(
        &self,
        run: RunId,
    ) -> Result<Option<projections::RunProjectionRow>> {
        Ok(projections::postgres::read(
            &self.store,
            projections::postgres::Selection::Run(&run.to_string()),
        )
        .await?
        .pop())
    }

    pub async fn stage_summaries(&self, run: RunId) -> Result<Vec<projections::StageSummaryRow>> {
        projections::operator::stages(&self.store, &run.to_string()).await
    }

    pub async fn pending_inbox(&self) -> Result<Vec<projections::ApprovalInboxRow>> {
        projections::operator::inbox(&self.store).await
    }

    pub async fn work_for_run(&self, run: RunId) -> Result<Vec<WorkItem>> {
        let _admission = self.store.publication_read().await;
        authority::native::require_confirmed(&self.store)?;
        authority::advance::read(&self.store, None, Some(run.to_string()), None).await
    }

    pub async fn claim_advances(
        &self,
        claims: &AdvanceClaims,
        stopping: impl FnMut() -> bool + Send,
    ) -> Result<AdvanceBatch> {
        let store = &self.store;
        let result = claims
            .capture(advance::claim(
                Some(&store.id),
                store,
                queue::Lane::Coordinator,
                Some(claims),
                stopping,
                chrono::Utc::now,
            ))
            .await?;
        Ok(match result {
            advance::Dispatch::Prefix(items) => AdvanceBatch::Claimed(items),
            advance::Dispatch::Other(_) => AdvanceBatch::OtherCoordinatorPending,
            advance::Dispatch::Stopped => AdvanceBatch::Stopped,
            advance::Dispatch::Empty => AdvanceBatch::Empty,
            advance::Dispatch::Single(_) => anyhow::bail!("missing_advance_reservation"),
        })
    }

    /// Bind the engine's prepared prompts to a compiled, independent initial
    /// task set. This commits the entire first stage before any provider claim.
    pub async fn dispatch_initial_tasks(
        &self, prepared: &PreparedAdvanceClaim, prompts: &[String],
    ) -> Result<Vec<WorkItem>> {
        let id = prepared.item().run_id.context("missing_initial_run")?;
        let run = self.run(id).await?.context("unknown_initial_run")?;
        authority::native::transition::tasks::dispatch(&self.store, prepared, &run, prompts).await
    }

    /// The original post-publication advance is the only owner of the last
    /// task checkpoint. No caller supplies a replacement result or stage id.
    pub async fn finish_published_stage(
        &self, prepared: &PreparedAdvanceClaim,
    ) -> Result<domain::ids::StageExecutionId> {
        Ok(self.settle_publication(prepared, false).await?.0)
    }

    /// The successor is sealed against the original publication and cursor.
    /// Its completion can be resumed on a freshly restored owner.
    pub async fn advance_published_tasks(&self, prepared: &PreparedAdvanceClaim) -> Result<String> {
        self.settle_publication(prepared, true).await?.1.context("missing_task_successor")
    }

    async fn settle_publication(
        &self, prepared: &PreparedAdvanceClaim, forward: bool,
    ) -> Result<(domain::ids::StageExecutionId, Option<String>)> {
        let id = prepared.item().run_id.context("missing_published_run")?;
        let run = self.run(id).await?.context("unknown_published_run")?;
        let stages = self.stages(id).await?;
        let [stage] = stages.as_slice() else {
            anyhow::bail!("ambiguous_published_stage")
        };
        let observed = self.stage_activity(id, stage.id).await?;
        let next = authority::native::transition::tasks::finish(
            &self.store, prepared, &run, stage, &observed, forward,
        ).await?;
        Ok((stage.id, next))
    }

    /// The compiled initial manual stage enters the waiting state with its
    /// request, applied progress and exact first-dispatch completion.
    pub async fn request_initial_gate(
        &self,
        prepared: &PreparedAdvanceClaim,
        stage: &domain::stage::StageExecution,
    ) -> Result<domain::approval::Approval> {
        use authority::native::transition::{initial, stage::Delivery};
        let run = self.run(stage.run_id).await?.context("unknown_start_run")?;
        initial::request(
            self.store.clone(), prepared.item(), prepared.claim().owner.clone(),
            &run, stage, Delivery::CompleteInitial,
        )
        .await
    }

    /// Commit a frozen, unambiguous grant transition and its successor.
    pub async fn advance_granted_gate(&self, prepared: &PreparedAdvanceClaim) -> Result<String> {
        let id = prepared.item().run_id.context("missing_granted_run")?;
        let run = self.run(id).await?.context("unknown_granted_run")?;
        authority::native::transition::continuation::advance(&self.store, prepared, &run).await
    }

    /// Settle an empty terminal state and its exact parent receipt together.
    pub async fn finish_terminal(
        &self, prepared: &PreparedAdvanceClaim,
    ) -> Result<domain::ids::StageExecutionId> {
        let id = prepared.item().run_id.context("missing_end_run")?;
        let run = self.run(id).await?.context("unknown_end_run")?;
        authority::native::transition::continuation::finish(&self.store, prepared, &run).await
    }

    /// Publish the gate, its checkpoint, the inbox and the completion
    /// receipt for this exact retry in the same PostgreSQL transaction.
    pub async fn request_retry_gate(
        &self,
        prepared: &PreparedAdvanceClaim,
    ) -> Result<domain::approval::Approval> {
        let run = prepared.item().run_id.context("missing_retry_run")?;
        let expected = self.run(run).await?.context("unknown_retry_run")?;
        authority::native::transition::stage::request_retry(&self.store, prepared, &expected).await
    }

    pub async fn finish_advance(
        &self,
        item: &WorkItem,
        finish: AdvanceAttemptFinish,
    ) -> Result<bool> {
        let store = &self.store;
        let _guard = store.publication_read().await;
        authority::native::require_confirmed(store)?;
        let (_, status, error, scheduled) = finish.fields(item.attempt_count);
        advance_lifecycle::finish_owned(
            store,
            Some(&store.id),
            advance_lifecycle::Lease::Claimed(item),
            status,
            error.as_deref(),
            scheduled.as_deref(),
        )
        .await
    }

    pub async fn recover_abandoned(&self, item: &str) -> Result<u64> {
        let store = &self.store;
        let _guard = store.publication_read().await;
        authority::native::require_confirmed(store)?;
        advance_lifecycle::sweep_owned(
            store,
            Some(&store.id),
            advance_lifecycle::Sweep::Abandoned(item),
            chrono::Utc::now(),
            "startup_repair_abandoned_advance_run",
        )
        .await
    }

    pub async fn authorize(
        &self,
        recipient: &Recipient,
        sources: &[SourceProvenance],
    ) -> Result<AuthorizationReceipt> {
        access::search_postgres::authorize_bound(&self.store, recipient, sources).await
    }

    /// Read the exact producing generation from the admitted owner. The
    /// release transaction rechecks the full preflight graph after body I/O.
    pub async fn read_exact(
        &self,
        recipient: &Recipient,
        source: &domain::review_context::SourceReference,
    ) -> Result<crate::repos::workflow_outputs::OutputVersion> {
        ensure!(
            matches!(recipient, Recipient::Principal { run_id, principal_id }
                if *run_id == source.run_id && !principal_id.is_empty()),
            access::AccessError::NotFound
        );
        source.validate()?;
        let roots = [SourceProvenance::WorkflowOutput { source: source.clone() }];
        let preflight = self.authorize(recipient, &roots).await?;
        let record = crate::repos::workflow_outputs::exact_version(&self.store, source, true).await?;
        self.release_principal(recipient, &roots, Some(&preflight)).await?;
        Ok(record)
    }

    pub async fn release_principal(
        &self,
        recipient: &Recipient,
        sources: &[SourceProvenance],
        cached: Option<&AuthorizationReceipt>,
    ) -> Result<AuthorizationReceipt> {
        access::principal_release::release(&self.store, recipient, sources, cached).await
    }

    /// The admission barrier covers the server commit. Cancellation or an
    /// ambiguous reply leaves this handle fenced until an independent reopen.
    pub async fn configure(&self, run: RunId, expected: i64, rules: &[PolicyRule]) -> Result<i64> {
        access::validate_policy_rules(run, rules)?;
        let store = &self.store;
        let _exclusive = store.authority.write().await;
        authority::native::require_confirmed(store)?;
        let mut tx = store.pg.begin().await?;
        sqlx::query("SET LOCAL lock_timeout='2s'")
            .execute(&mut *tx)
            .await?;
        store.lock_pg(&mut tx).await?;
        let access::policy_postgres::Replacement { version, high, token, .. } =
            access::policy_postgres::replace(&mut tx, store, run, expected, rules).await?;
        store.authority.set_uncertain(true);
        tx.commit().await.context("policy_commit_outcome_unknown")?;
        store.authority.install_frontier(high, token);
        store.authority.set_uncertain(false);
        Ok(version)
    }
}
