//! Select a private response on the publication owner. Never retain a
//! connection or lock during object I/O. Recheck the exact receipt and
//! live attempt afterwards, including input and destination versions.
use super::*;
use crate::{repos::execution_source_scopes::ActiveWorkflowExecution, session_store::Store};
use anyhow::Context;

struct Attempt<'a> {
    run: RunId,
    stage: &'a str,
    item: &'a str,
    agent: &'a str,
    generation: i64,
    interrupted: bool,
}

impl Attempt<'_> {
    // The locked, superseded claim and the replacement share the same work item.
    // Copy only bindings whose descriptor is in the submitted receipt. A body
    // digest or a staged upload alone never grants access to the replacement.
    async fn transfer_proofs(
        &self,
        tx: &mut authority::Tx,
        source: &str,
        hashes: &BTreeMap<String, String>,
    ) -> Result<()> {
        let run = self.run.to_string();
        let proofs: Vec<(String, String, i64)> = sqlx::query_as(
            "SELECT name, sha256, byte_length FROM public.workflow_output_proofs
             WHERE store_id=$1 AND run_id=$2 AND stage_execution_id=$3 AND agent_execution_id=$4
               AND base_generation=$5 AND accepted_generation IS NULL FOR UPDATE",
        )
        .bind(&tx.id).bind(&run).bind(self.stage).bind(source).bind(self.generation)
        .fetch_all(&mut *tx.pg).await?;
        for (name, sha256, size) in proofs {
            let proof = crate::repos::workflow_outputs::proofs::Proof {
                sha256,
                byte_length: size.try_into()?,
            };
            if hashes.get(&name) != Some(&sha256_hex(proof.descriptor().as_bytes())) {
                continue;
            }
            sqlx::query(
                "INSERT INTO public.workflow_output_proofs
                 (store_id,run_id,stage_execution_id,agent_execution_id,base_generation,name,
                  sha256,byte_length,created_at) VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9)",
            )
            .bind(&tx.id).bind(&run).bind(self.stage).bind(self.agent).bind(self.generation)
            .bind(name).bind(proof.sha256).bind(size).bind(Utc::now().to_rfc3339())
            .execute(&mut *tx.pg).await?;
        }
        Ok(())
    }

    async fn previous(
        &self,
        tx: &mut authority::Tx,
        task: &TaskPayload,
        attempt: i64,
    ) -> Result<Option<String>> {
        let saved: Option<(String,String,String,i64)> = sqlx::query_as(
            "SELECT source_agent_execution_id,stage_execution_id,source_work_item_id,expected_generation
             FROM public.workflow_output_recovery_sources WHERE store_id=$1 AND run_id=$2 AND agent_execution_id=$3")
            .bind(&tx.id).bind(self.run.to_string()).bind(self.agent).fetch_optional(&mut *tx.pg).await?;
        if let Some((source, stage, item, generation)) = saved {
            ensure!(
                stage == self.stage
                    && item == self.item
                    && generation == self.generation
                    && source != self.agent,
                OutputError::Scope
            );
            return Ok(Some(source));
        }
        if attempt <= 1 {
            return Ok(None);
        }
        Ok(sqlx::query_scalar(
            "SELECT COALESCE(r.source_agent_execution_id,d.agent_execution_id)
             FROM public.workflow_output_submissions d
             JOIN public.workflow_output_submission_origins o USING(store_id,run_id,stage_execution_id,agent_execution_id)
             JOIN public.publication_guards c ON c.store_id=d.store_id AND c.relation='control_artifact_source_generation_claims'
              AND c.facts->>'run_id'=d.run_id AND c.facts->>'agent_execution_id'=d.agent_execution_id
              AND c.facts->>'stage_execution_id'=d.stage_execution_id AND c.facts->>'source_work_item_id'=$4
              AND c.facts->>'superseded'='1'
             JOIN public.publication_guards a ON a.store_id=d.store_id AND a.relation='control_agent_executions'
              AND a.identity=d.agent_execution_id AND a.facts->>'status'='cancelled'
             LEFT JOIN public.workflow_output_recovery_sources r ON r.store_id=d.store_id AND r.run_id=d.run_id
              AND r.agent_execution_id=d.agent_execution_id AND r.stage_execution_id=d.stage_execution_id
              AND r.source_work_item_id=$4 AND r.expected_generation=$6
             WHERE d.store_id=$1 AND d.run_id=$2 AND d.stage_execution_id=$3 AND o.source_work_item_id=$4
              AND d.agent_execution_id<>$5 AND d.expected_generation=$6 AND d.task_name=$7
              AND NOT EXISTS(SELECT 1 FROM public.workflow_output_generations g WHERE g.store_id=d.store_id
                AND g.run_id=d.run_id AND g.agent_execution_id=d.agent_execution_id)
             ORDER BY d.created_at DESC,d.agent_execution_id LIMIT 1")
            .bind(&tx.id).bind(self.run.to_string()).bind(self.stage).bind(self.item)
            .bind(self.agent).bind(self.generation).bind(&task.task_name).fetch_optional(&mut *tx.pg).await?)
    }

    async fn select(&self, pool: &PgPool) -> Result<Option<(String, Value)>> {
        let mut tx = authority::begin(pool)
            .await?
            .context(StorageError::Unavailable)?;
        let run = self.run.to_string();
        if !self.interrupted {
            let absent:bool=sqlx::query_scalar(
                "SELECT NOT EXISTS(SELECT 1 FROM public.workflow_output_submissions WHERE store_id=$1 AND run_id=$2 AND agent_execution_id=$3)
                   AND NOT EXISTS(SELECT 1 FROM public.workflow_output_submission_origins WHERE store_id=$1 AND run_id=$2 AND agent_execution_id=$3)
                   AND NOT EXISTS(SELECT 1 FROM public.publication_drafts WHERE store_id=$1 AND run_id=$2 AND agent_execution_id=$3)
                   AND NOT EXISTS(SELECT 1 FROM public.publication_settlements WHERE store_id=$1 AND run_id=$2 AND agent_execution_id=$3)")
                .bind(&tx.id).bind(&run).bind(self.agent).fetch_one(&mut *tx.pg).await?;
            if absent {
                tx.pg.rollback().await?;
                return Ok(None);
            }
        }
        let live = ActiveWorkflowExecution::from_owner(
            &mut tx,
            self.run,
            self.stage,
            self.agent,
            self.item,
            self.generation,
        )
        .await?;
        let payload: Value = serde_json::from_str(live.task_payload_json())?;
        let task: TaskPayload = serde_json::from_value(payload.clone())?;
        let source = if self.interrupted {
            let Some(source) = self
                .previous(&mut tx, &task, live.facts().attempt_count)
                .await?
            else {
                tx.pg.rollback().await?;
                return Ok(None);
            };
            let allowed:bool=sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM public.publication_guards c
                   JOIN public.publication_guards a ON a.store_id=c.store_id AND a.relation='control_agent_executions'
                    AND a.identity=$5 AND a.facts->>'status'='cancelled'
                   WHERE c.store_id=$1 AND c.relation='control_artifact_source_generation_claims'
                     AND c.facts->>'run_id'=$2 AND c.facts->>'stage_execution_id'=$3
                     AND c.facts->>'source_work_item_id'=$4 AND c.facts->>'agent_execution_id'=$5
                     AND c.facts->>'superseded'='1')")
                .bind(&tx.id).bind(&run).bind(self.stage).bind(self.item).bind(&source)
                .fetch_one(&mut *tx.pg).await?;
            ensure!(allowed && source != self.agent, OutputError::Scope);
            source
        } else {
            for field in [
                "worktree_write_enabled",
                "requires_xcode_host_execution",
                "xcode_broker_required",
                "xcode_shim_injection_signal",
            ] {
                ensure!(
                    payload[field].is_null() || payload[field] == false || payload[field] == 0,
                    OutputError::Scope
                );
            }
            ensure!(
                payload["requested_mcp_server_ids"].is_null()
                    || payload["requested_mcp_server_ids"]
                        .as_array()
                        .is_some_and(|ids| ids.iter().all(|id| id != "xcode")),
                OutputError::Scope
            );
            self.agent.to_owned()
        };
        let row: (String,String) = sqlx::query_as(
            "SELECT (to_jsonb(s)-'store_id')::text,(to_jsonb(o)-'store_id')::text
             FROM public.workflow_output_submissions s
             JOIN public.workflow_output_submission_origins o USING(store_id,run_id,stage_execution_id,agent_execution_id)
             WHERE s.store_id=$1 AND s.run_id=$2 AND s.stage_execution_id=$3 AND s.agent_execution_id=$4
               AND o.source_work_item_id=$5 AND s.expected_generation=$6
               AND NOT EXISTS(SELECT 1 FROM public.workflow_output_generations g WHERE g.store_id=$1 AND g.run_id=$2 AND g.agent_execution_id=$4)
             FOR SHARE OF s,o")
            .bind(&tx.id).bind(&run).bind(self.stage).bind(&source).bind(self.item).bind(self.generation)
            .fetch_optional(&mut *tx.pg).await?.context(OutputError::Scope)?;
        let receipt: Value = serde_json::from_str(&row.0)?;
        let origin: Value = serde_json::from_str(&row.1)?;
        ensure!(
            verify_receipt(&receipt, &origin)?.0 == serde_json::to_value(task)?,
            OutputError::Scope
        );
        let hashes: BTreeMap<String, String> = serde_json::from_str(
            receipt["output_hashes_json"]
                .as_str()
                .context(StorageError::Integrity)?,
        )?;
        ensure!(!hashes.is_empty(), OutputError::InvalidRequest);
        if self.interrupted {
            let linked = sqlx::query(
                "INSERT INTO public.workflow_output_recovery_sources
                 (store_id,run_id,agent_execution_id,stage_execution_id,source_work_item_id,source_agent_execution_id,expected_generation)
                 VALUES($1,$2,$3,$4,$5,$6,$7) ON CONFLICT(store_id,run_id,agent_execution_id) DO NOTHING")
                .bind(&tx.id).bind(&run).bind(self.agent).bind(self.stage).bind(self.item).bind(&source).bind(self.generation)
                .execute(&mut *tx.pg).await?;
            if linked.rows_affected() == 1 {
                self.transfer_proofs(&mut tx, &source, &hashes).await?;
                tx.commit(None).await?;
            } else {
                sqlx::query("SELECT 1 FROM public.workflow_output_recovery_sources
                    WHERE store_id=$1 AND run_id=$2 AND agent_execution_id=$3 AND stage_execution_id=$4
                    AND source_work_item_id=$5 AND source_agent_execution_id=$6 AND expected_generation=$7")
                    .bind(&tx.id).bind(&run).bind(self.agent).bind(self.stage).bind(self.item).bind(&source)
                    .bind(self.generation).fetch_optional(&mut *tx.pg).await?.context(OutputError::Scope)?;
                tx.pg.rollback().await?;
            }
        } else {
            let names = hashes.keys().cloned().collect::<Vec<_>>();
            let stale: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM public.workflow_output_versions
                 WHERE store_id=$1 AND run_id=$2 AND generation>$3 AND name=ANY($4))
                 OR EXISTS(SELECT 1 FROM public.workflow_output_absences
                 WHERE store_id=$1 AND run_id=$2 AND generation>$3 AND name=ANY($4))",
            )
            .bind(&tx.id)
            .bind(&run)
            .bind(self.generation)
            .bind(&names)
            .fetch_one(&mut *tx.pg)
            .await?;
            ensure!(!stale, OutputError::GenerationConflict);
            tx.pg.rollback().await?;
        }
        Ok(Some((source, receipt)))
    }
}

pub(in crate::repos::workflow_outputs::submissions) async fn resume(
    pool: &PgPool,
    store: &Store,
    run: RunId,
    stage: &str,
    item: &str,
    agent: &str,
    generation: i64,
    interrupted: bool,
) -> Result<Option<OutputSubmission>> {
    let claim = Attempt {
        run,
        stage,
        item,
        agent,
        generation,
        interrupted,
    };
    let Some((source, receipt)) = claim.select(pool).await? else {
        return Ok(None);
    };
    let draft = read(pool, store, run, stage, &source)
        .await?
        .context(OutputError::Corrupt)?;
    let hashes: BTreeMap<String, String> = serde_json::from_str(
        receipt["output_hashes_json"]
            .as_str()
            .context(StorageError::Integrity)?,
    )?;
    ensure!(
        draft.expected_generation == generation
            && draft.idempotency_key == receipt["idempotency_key"]
            && draft.outputs.len() == hashes.len()
            && draft
                .outputs
                .iter()
                .all(|(name, value)| hashes.get(name) == Some(&sha256_hex(value.as_bytes()))),
        OutputError::Corrupt
    );
    ensure!(
        claim.select(pool).await? == Some((source, receipt)),
        OutputError::Scope
    );
    Ok(Some(draft))
}
