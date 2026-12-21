//! Resolve active execution, operator decision and metadata in the same
//! publication prefix. No content or launch permit is reconstructed here.
use super::*;
use crate::session_store::authority::{guards, native::Tx};

impl ActiveWorkflowExecution {
    pub(in crate::repos) async fn from_owner(
        tx: &mut Tx,
        run: RunId,
        stage: &str,
        agent: &str,
        item: &str,
        generation: i64,
    ) -> Result<Self> {
        sqlx::query("SELECT pg_advisory_xact_lock_shared(hashtextextended($1 || ':' || $2, 1))")
            .bind(&tx.id)
            .bind(run.to_string())
            .execute(&mut *tx.pg)
            .await?;
        let row = guards::active(tx, run, stage, agent, None).await?;
        let task_payload_json: String = row.try_get("payload_json")?;
        let task: TaskPayload = serde_json::from_str(&task_payload_json)?;
        ensure!(
            item == row.try_get::<String, _>("work_item_id")?,
            OutputError::Scope
        );
        ensure!(
            generation >= 0 && generation == task.workflow_output_generation,
            OutputError::GenerationConflict
        );
        let allowed_outputs = task
            .allowed_outputs()?
            .into_iter()
            .map(str::to_owned)
            .collect();
        let workflow_sha256: String = row
            .try_get::<Option<String>, _>("workflow_sha256")?
            .ok_or(OutputError::Scope)?;
        let catalog_sha256: String = row
            .try_get::<Option<String>, _>("catalog_sha256")?
            .ok_or(OutputError::Scope)?;
        let (workflow_json,catalog_json,consistent):(String,String,bool)=sqlx::query_as(
            "SELECT facts->>'workflow_snapshot_json',facts->>'catalog_snapshot_json',
                $3<=COALESCE((SELECT MAX(generation) FROM public.workflow_output_generations
                    WHERE store_id=$1 AND run_id=$2),0)
                AND NOT EXISTS(SELECT 1 FROM public.workflow_output_versions
                    WHERE store_id=$1 AND run_id=$2 AND generation>$3 AND name=ANY($4))
                AND NOT EXISTS(SELECT 1 FROM public.workflow_output_absences
                    WHERE store_id=$1 AND run_id=$2 AND generation>$3 AND name=ANY($4))
             FROM public.publication_guards WHERE store_id=$1 AND relation='control_run_snapshots'
                AND identity=$2 AND facts->>'workflow_snapshot_hash'=$5 AND facts->>'catalog_snapshot_hash'=$6
                AND NOT EXISTS(SELECT 1 FROM public.publication_guards c
                   WHERE c.store_id=$1 AND c.relation='artifact_source_generation_claims'
                       AND c.facts->>'run_id'=$2 AND c.facts->>'owner_kind'='stage_execution'
                       AND c.facts->>'owner_id'=$7 AND c.facts->>'agent_execution_id'=$8
                       AND c.facts->>'source_work_item_id'<>$9 AND c.facts->>'claim_state'='active'
                       AND c.facts->>'closed_at' IS NULL)")
            .bind(&tx.id).bind(run.to_string()).bind(generation).bind(&task.task_inputs)
            .bind(&workflow_sha256).bind(&catalog_sha256).bind(stage).bind(agent).bind(item)
            .fetch_optional(&mut *tx.pg).await?.ok_or(OutputError::Scope)?;
        ensure!(consistent, OutputError::GenerationConflict);
        ensure!(
            sha256_hex(workflow_json.as_bytes()) == workflow_sha256
                && sha256_hex(catalog_json.as_bytes()) == catalog_sha256,
            OutputError::Scope
        );
        let mut visible_inputs = BTreeMap::new();
        if generation > 0 && !task.task_inputs.is_empty() {
            let versions:Vec<(String,i64,String,String)>=sqlx::query_as(
                "SELECT DISTINCT ON(v.name) v.name,v.generation,v.sha256,g.inputs_json
                 FROM public.workflow_output_versions v
                 JOIN public.workflow_output_generations g USING(store_id,run_id,generation)
                 JOIN public.publication_guards s ON s.store_id=v.store_id AND s.relation='stage_executions'
                    AND s.identity=g.stage_execution_id AND s.facts->>'run_id'=v.run_id
                 WHERE v.store_id=$1 AND v.run_id=$2 AND v.generation<=$3 AND v.name=ANY($4)
                   AND NOT EXISTS(SELECT 1 FROM public.workflow_output_absences x WHERE x.store_id=v.store_id
                      AND x.run_id=v.run_id AND x.name=v.name AND x.generation>v.generation AND x.generation<=$3)
                 ORDER BY v.name,v.generation DESC")
                .bind(&tx.id).bind(run.to_string()).bind(generation).bind(&task.task_inputs)
                .fetch_all(&mut *tx.pg).await?;
            for (name, producing_generation, source_sha256, inputs) in versions {
                let _: Vec<String> = serde_json::from_str(&inputs)?;
                let source = SourceReference {
                    run_id: run,
                    name: name.clone(),
                    producing_generation,
                    source_sha256,
                };
                source.validate()?;
                visible_inputs.insert(name, source);
            }
        }
        let facts = ExecutionFacts {
            approval_granted: row.try_get("approval_granted")?,
            run_id: run,
            idea_id: row.try_get("idea_id")?,
            stage_execution_id: stage.into(),
            stage_id: row.try_get("stage_id")?,
            agent_execution_id: agent.into(),
            agent_id: row.try_get("agent_id")?,
            provider: row.try_get("provider")?,
            work_item_id: item.into(),
            attempt_count: row.try_get("attempt_count")?,
            claimed_at: row.try_get("claimed_at")?,
            session_generation_id: row.try_get("current_session_generation_id")?,
            generation,
            task_name: task.task_name,
            task_inputs: task.task_inputs,
            allowed_outputs,
            visible_inputs,
            workflow_sha256,
            catalog_sha256,
            task_payload_sha256: sha256_hex(task_payload_json.as_bytes()),
        };
        Ok(Self {
            facts,
            task_payload_json,
            workflow_json,
            catalog_json,
        })
    }

    pub(in crate::repos) async fn require_owner(&self, tx: &mut Tx) -> Result<()> {
        let f = self.facts();
        let current = Self::from_owner(
            tx,
            f.run_id,
            &f.stage_execution_id,
            &f.agent_execution_id,
            &f.work_item_id,
            f.generation,
        )
        .await?;
        ensure!(current.facts() == f, OutputError::Scope);
        Ok(())
    }
}
