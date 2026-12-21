//! Agent result intake for an execution namespace with no paired projection.
//! Both phases are called by the engine holding the original running attempt.
//! A previous preflight is only an expectation, never release authority.
use super::{
    native::{self, Settlement},
    *,
};
use crate::{
    repos::review_source_access::{
        search_postgres, AuthorizationReceipt, Recipient, SourceProvenance,
    },
    session_store::{
        authority::{guards, native as owner},
        Store,
    },
    work_item::{WorkItem, WorkItemKind, WorkItemStatus},
};
use anyhow::{ensure, Context};
use std::sync::Arc;

pub(crate) struct Response<'a> {
    pub store: &'a Arc<Store>,
    pub item: &'a WorkItem,
    pub grant: &'a AuthorizationReceipt,
}

impl Response<'_> {
    pub(super) async fn transaction(&self, req: &CommitOutputs<'_>) -> Result<owner::Tx> {
        let store = self.store;
        let item = self.item;
        let agent = req.agent_execution_id.ok_or(OutputError::Scope)?;
        let Recipient::Agent {
            run_id,
            stage_execution_id,
            role_id,
            agent_execution_id,
        } = &self.grant.recipient
        else {
            return Err(OutputError::Scope.into());
        };
        ensure!(
            item.kind == WorkItemKind::InvokeAgent
                && item.status == WorkItemStatus::Running
                && item.attempt_count > 0
                && item.run_id == Some(req.run_id)
                && *run_id == req.run_id
                && req.stage_execution_id == stage_execution_id
                && agent == agent_execution_id,
            OutputError::Scope
        );
        // Only a task without declared inputs or scoped reviewer context can
        // use this entry point. The implicit Idea remains a protected root.
        let payload: serde_json::Value = serde_json::from_str(&item.payload_json)?;
        let task: submissions::TaskPayload = serde_json::from_str(&item.payload_json)?;
        let generation = payload["p058_claimed"]["session_generation_id"]
            .as_str()
            .filter(|s| !s.is_empty())
            .ok_or(OutputError::Scope)?;
        ensure!(
            payload["p058_claimed"]["agent_execution_id"] == agent
                && payload["workflow_output_execution"] == agent
                && payload["workflow_data_plane"] == "forge_api_v1"
                && payload["run_id"] == req.run_id.to_string()
                && payload["stage_execution_id"] == req.stage_execution_id
                && payload["agent_id"].as_str() == Some(role_id.as_str())
                && task.workflow_output_generation == req.expected_generation
                && task.task_inputs.is_empty()
                && req.inputs.is_empty()
                && !req.outputs.is_empty(),
            OutputError::Scope
        );
        let allowed = task.allowed_outputs()?;
        ensure!(
            req.outputs.keys().all(|n| allowed.contains(n.as_str())),
            OutputError::Undeclared
        );
        let mut tx = owner::standalone(store).await?;
        let frontier = store.execution_confirmed();
        let run = req.run_id.to_string();
        // Policy replacement takes this frontier FOR UPDATE. Verify on a
        // subsequent snapshot and hold through the submission or settlement.
        let live: Option<i64> = sqlx::query_scalar(
            "SELECT applied_seq FROM public.execution_frontiers WHERE store_id=$1 FOR SHARE",
        )
        .bind(&tx.id)
        .fetch_optional(&mut *tx.pg)
        .await?;
        ensure!(live == Some(frontier), StorageError::Unavailable);
        // Keep the run key before all state rows, including on replay. Two
        // competing settlements must never try to upgrade shared row locks.
        sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1 || ':' || $2, 1))")
            .bind(&tx.id)
            .bind(&run)
            .execute(&mut *tx.pg)
            .await?;
        let idea: Option<String> = sqlx::query_scalar(include_str!("response.sql"))
            .bind(&tx.id)
            .bind(&run)
            .bind(&item.id)
            .bind(item.attempt_count)
            .bind(&item.payload_json)
            .bind(agent)
            .bind(req.stage_execution_id)
            .bind(generation)
            .bind(&item.stage_id)
            .fetch_optional(&mut *tx.pg)
            .await?;
        let idea_id = idea
            .ok_or(OutputError::Scope)?
            .parse()
            .context("invalid_publication_idea")?;
        let roots = [SourceProvenance::IdeaSeed {
            run_id: req.run_id,
            idea_id,
        }];
        let graph = search_postgres::source_graph(
            &mut tx.pg,
            store,
            frontier,
            &self.grant.recipient,
            &roots,
        )
        .await?;
        ensure!(graph.receipt == *self.grant, OutputError::Scope);
        Ok(tx)
    }

    async fn route(&self, req: &CommitOutputs<'_>) -> Result<routes::Route> {
        let route = guards::route_for_store(self.store, req.run_id).await?;
        ensure!(
            route.run_id == req.run_id.to_string()
                && route.state == "active"
                && route.backend == review_storage::POSTGRES_BACKEND,
            StorageError::RouteChanged
        );
        Ok(route)
    }

    pub(crate) async fn submit(&self, req: &CommitOutputs<'_>) -> Result<()> {
        validate_request(req)?;
        let route = self.route(req).await?;
        let external = req
            .outputs
            .keys()
            .filter(|name| review_storage::is_review_output(name))
            .cloned()
            .collect::<BTreeSet<_>>();
        let objects = Objects::new_external(
            self.store.object_root.clone(),
            req.outputs,
            external.clone(),
        )?;
        let hash = fingerprint(req, &BTreeSet::new(), &objects)?;
        submissions::native::submit(
            submissions::native::Writer::Execution(self),
            req,
            Utc::now().timestamp_millis(),
            None,
            None,
            &hash,
            objects,
            &route,
            &external,
        )
        .await
    }

    pub(crate) async fn publish(
        &self,
        req: &CommitOutputs<'_>,
        settlement: Settlement,
    ) -> Result<()> {
        let payload: serde_json::Value = serde_json::from_str(&self.item.payload_json)?;
        let key = serde_json::from_value::<
            domain::artifact_contracts::ArtifactSourceGenerationClaimKey,
        >(payload["p058_claimed"]["artifact_claim_key"].clone())?;
        ensure!(
            settlement.claim == key && key.source_work_item_id == self.item.id,
            OutputError::Scope
        );
        let mut prepared = PreparedCommit::new(
            req,
            Objects::new(self.store.object_root.clone(), req.outputs)?,
        )?;
        let tx = self.transaction(req).await?;
        // A provider response must revalidate its own grant and exact
        // attempt at reservation. Release this transaction before doing so.
        let native::Basis { task, sources, reservation } =
            native::basis_tx(tx, req, &mut prepared).await?;
        drop(reservation);
        let route = self.route(req).await?;
        if prepared.replay_generation.is_none() {
            if let Err(failure) = self.prepare(&mut prepared, route, task, sources).await {
                // A competing final commit can consume the private lease.
                // Reconcile its exact immutable receipt, never retry a call.
                let mut tx = self.transaction(req).await?;
                if native::replay_state(&mut tx, &req.run_id.to_string(), &prepared)
                    .await?
                    .is_none()
                {
                    return Err(failure);
                }
            }
        }
        let tx = self.transaction(req).await?;
        match native::accept_tx(tx, &prepared, settlement).await? {
            native::Outcome::Accepted => Ok(()),
            native::Outcome::HostInterrupted => anyhow::bail!("host_interrupted"),
            native::Outcome::Coupled => Err(OutputError::Scope.into()),
        }
    }

    async fn prepare(
        &self,
        prepared: &mut PreparedCommit<'_>,
        route: routes::Route,
        task: Option<submissions::TaskPayload>,
        sources: BTreeMap<String, candidates::SourceBasis>,
    ) -> Result<()> {
        let req = prepared.req;
        let decisions = review_storage::decisions::extract(req.run_id, req.outputs)?;
        let (manifest, bytes) = candidate_manifest(prepared, &route, task, sources, decisions)?;
        let candidate = candidates::reserve_postgres(
            self.transaction(req).await?,
            &route,
            manifest,
            req.idempotency_key,
            &prepared.request_hash,
        )
        .await?;
        prepared
            .objects
            .make_durable_except(&candidate.manifest.remote_outputs)
            .await?;
        if candidate.manifest.requires_postgres_bodies() {
            candidate.retain_for_validation(&self.store.body_root, req.outputs, &bytes)?;
            candidates::publish_owned(self.store, &candidate, req.outputs).await?;
        }
        candidates::mark_postgres(self.transaction(req).await?, &candidate).await?;
        prepared.candidate = Some(candidate);
        prepared.route = Some(route);
        Ok(())
    }
}
