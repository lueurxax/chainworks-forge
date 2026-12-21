struct Execution {
    run: RunId,
    stage: String,
    agent: String,
}

impl Execution {
    async fn proof_producer(pool: &PgPool) -> Result<Self> {
        let exec = Self::seed(pool).await?;
        // This is a root producer. The review fixture's unseeded mandatory
        // backlog correctly makes derived sources unavailable to readers.
        sqlx::query("UPDATE work_items SET payload_json=(payload_json::jsonb||jsonb_build_object('task_inputs',json_build_array()))::text WHERE id=$1")
            .bind(&exec.agent).execute(pool).await?;
        Ok(exec)
    }

    async fn seed(pool: &PgPool) -> Result<Self> {
        let run = RunId::new();
        let idea = IdeaId::new().to_string();
        let stage = StageExecutionId::new().to_string();
        sqlx::query("INSERT INTO ideas (id,title,body,created_at) VALUES ($1,'test','test','now')")
            .bind(&idea)
            .execute(pool)
            .await?;
        sqlx::query("INSERT INTO runs (id,idea_id,status,workflow_id,workflow_title,workspace_root,artifact_root,started_at,current_state)
                     VALUES ($1,$2,'running','wf','wf','unused','unused','now','review')")
            .bind(run.to_string()).bind(idea).execute(pool).await?;
        sqlx::query("INSERT INTO stage_executions (id,run_id,stage_id,label,status,started_at) VALUES ($1,$2,'review','review','running','now')")
            .bind(&stage).bind(run.to_string()).execute(pool).await?;
        let mut exec = Self {
            run,
            stage,
            agent: String::new(),
        };
        exec.agent = exec.new_agent(pool, "review", 0).await?;
        Ok(exec)
    }

    async fn new_agent(&self, pool: &PgPool, task: &str, generation: i64) -> Result<String> {
        let agent = AgentExecutionId::new().to_string();
        sqlx::query("INSERT INTO agent_executions (id,stage_execution_id,owner_id,agent_id,provider,status,started_at) VALUES ($1,$2,$3,'fred','test','running','now')")
            .bind(&agent).bind(&self.stage).bind(&self.stage).execute(pool).await?;
        let payload = json!({
            "task_name":task, "agent_id":"fred", "stage_execution_id": self.stage,
            "task_inputs": ["backlog"], "task_outputs": ["a", "b"],
            "declared_outputs": [{"output_name":"a","companion_output_name":"human"}],
            "workflow_output_generation":generation, "workflow_output_execution":agent,
            "workflow_data_plane":"forge_api_v1", "stage_id":"review","run_id":self.run,
            "p058_claimed":{"agent_execution_id":agent,"artifact_claim_key":{
                "run_id":self.run,"stage_execution_id":self.stage,"owner_kind":"stage_execution",
                "owner_id":self.stage,"agent_execution_id":agent,"source_work_item_id":agent
            }}
        });
        sqlx::query("INSERT INTO work_items (id,kind,payload_json,status,run_id,stage_id,attempt_count,created_at,scheduled_at) VALUES ($1,'invoke_agent',$2,'running',$3,'review',1,'now','now')")
            .bind(&agent).bind(payload.to_string()).bind(self.run.to_string()).execute(pool).await?;
        sqlx::query("INSERT INTO artifact_source_generation_claims
            (run_id,owner_id,stage_execution_id,agent_execution_id,source_work_item_id,created_at,updated_at)
            VALUES ($1,$2,$2,$3,$3,'now','now')")
            .bind(self.run.to_string()).bind(&self.stage).bind(&agent).execute(pool).await?;
        Ok(agent)
    }
}
