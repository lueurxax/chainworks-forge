//! A preparation consumes exactly one private creation under the live
//! controller epoch. The change stream contains only the durable receipt.
use super::*;
use crate::session_store::authority::native::Tx;
use serde_json::{json, Value};

pub(super) async fn prepare(
    tx: &mut Tx,
    controller: &ScopeController,
    active: &ActiveWorkflowExecution,
    layout: &RuntimeLayout,
) -> Result<()> {
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1 || ':' || $2,4))")
        .bind(&tx.id)
        .bind(&layout.scope_id)
        .execute(&mut *tx.pg)
        .await?;
    active.require_owner(tx).await?;
    let epoch = controller.epoch.to_string();
    let identity = serde_json::to_string(&controller.identity)?;
    let runtime = serde_json::to_string(layout)?;
    let at = Utc::now().to_rfc3339();
    let facts = active.facts();
    let execution = serde_json::to_string(facts)?;
    let guard = json!({
        "scope_id":layout.scope_id,"controller_epoch":epoch,"work_item_id":facts.work_item_id,
        "run_id":facts.run_id,"agent_execution_id":facts.agent_execution_id,
        "stage_execution_id":facts.stage_execution_id,"generation":facts.generation,
        "execution_facts_json":execution,"state":"prepared",
    });
    let inserted=sqlx::query("WITH transfer AS (
            UPDATE public.execution_source_custody SET custody_key=NULL,prepared_at=$7,
                runtime_layout_json=$8,execution_facts_json=$9
            WHERE store_id=$1 AND scope_id=$2 AND controller_epoch=$3 AND controller_identity_json=$4
              AND lifetime_label=$5 AND runtime_root=$6 AND custody_key IS NOT NULL AND prepared_at IS NULL
              AND EXISTS(SELECT 1 FROM public.publication_guards WHERE store_id=$1
                   AND relation='execution_source_controller' AND identity='1' AND facts->>'epoch'=$3 FOR SHARE)
            RETURNING store_id,scope_id)
        INSERT INTO public.publication_guards(store_id,relation,identity,facts)
          SELECT store_id,'execution_source_scopes',scope_id,$10::jsonb FROM transfer ON CONFLICT DO NOTHING")
        .bind(&tx.id).bind(&layout.scope_id).bind(&epoch).bind(&identity)
        .bind(layout.lifetime_label.to_string()).bind(layout.runtime_root.to_str())
        .bind(&at).bind(&runtime).bind(&execution).bind(guard.to_string())
        .execute(&mut *tx.pg).await?;
    ensure!(inserted.rows_affected() == 1, OutputError::Scope);
    Ok(())
}

pub(super) async fn observe(
    tx: &mut Tx,
    record: &ScopeRecord,
    receipt: &ObservationReceipt,
) -> Result<()> {
    record.active.require_owner(tx).await?;
    let at = Utc::now().to_rfc3339();
    let epoch = record.epoch.to_string();
    let observation = serde_json::to_string(receipt)?;
    let changed=sqlx::query("WITH observed AS (
        UPDATE public.execution_source_custody SET observed_at=$4,observation_json=$5
         WHERE store_id=$1 AND scope_id=$2 AND controller_epoch=$3 AND observed_at IS NULL
           AND execution_facts_json=$6 AND runtime_layout_json=$7 AND prepared_at IS NOT NULL
           AND EXISTS(SELECT 1 FROM public.publication_guards WHERE store_id=$1
              AND relation='execution_source_controller' AND identity='1' AND facts->>'epoch'=$3 FOR SHARE)
         RETURNING store_id,scope_id)
        UPDATE public.publication_guards g SET facts=g.facts || jsonb_build_object('state','observed')
        FROM observed o WHERE g.store_id=o.store_id AND g.relation='execution_source_scopes'
         AND g.identity=o.scope_id AND g.facts->>'controller_epoch'=$3 AND g.facts->>'state'='prepared'
         AND g.facts->>'execution_facts_json'=$6")
        .bind(&tx.id).bind(record.scope_id()).bind(&epoch).bind(&at).bind(&observation)
        .bind(serde_json::to_string(record.active.facts())?).bind(serde_json::to_string(&record.layout)?)
        .execute(&mut *tx.pg).await?;
    ensure!(changed.rows_affected() == 1, OutputError::Scope);
    Ok(())
}

impl ScopeRecord {
    pub(crate) async fn require_custody(&self, tx: &mut Tx) -> Result<()> {
        ensure!(Arc::ptr_eq(&self.storage.0,&tx.owner_store()),OutputError::Scope);
        self.custody_on(&mut tx.pg,&tx.id).await
    }

    pub(super) async fn custody_on(&self,conn:&mut PgConnection,id:&str)->Result<()> {
        self.require_open()?;
        let digest = self.observed_digest.get().ok_or(OutputError::Scope)?;
        let facts = self.active.facts();
        let observed: Option<String> = sqlx::query_scalar(
            "SELECT c.observation_json FROM public.execution_source_custody c
             JOIN public.publication_guards b ON b.store_id=c.store_id
               AND b.relation='execution_source_scopes' AND b.identity=c.scope_id
               AND b.facts->>'scope_id'=c.scope_id AND b.facts->>'state'='observed'
               AND b.facts->>'controller_epoch'=c.controller_epoch
               AND b.facts->>'execution_facts_json'=c.execution_facts_json
               AND b.facts->>'work_item_id'=$6 AND b.facts->>'agent_execution_id'=$7
               AND b.facts->>'run_id'=$8 AND b.facts->>'stage_execution_id'=$9
               AND (b.facts->>'generation')::BIGINT=$10
             JOIN public.publication_guards h ON h.store_id=c.store_id
               AND h.relation='execution_source_controller' AND h.identity='1'
               AND h.facts->>'epoch'=c.controller_epoch
             WHERE c.store_id=$1 AND c.scope_id=$2 AND c.controller_epoch=$3
               AND c.runtime_layout_json=$4 AND c.execution_facts_json=$5
               AND c.lifetime_label=$11 AND c.custody_key IS NULL
               AND c.runtime_root=$12 AND c.controller_identity_json=$13
               AND c.prepared_at IS NOT NULL AND c.observed_at IS NOT NULL
               AND c.observation_json IS NOT NULL AND c.completed_at IS NULL
             FOR SHARE OF c,b,h",
        )
        .bind(id)
        .bind(self.scope_id())
        .bind(self.epoch.to_string())
        .bind(serde_json::to_string(&self.layout)?)
        .bind(serde_json::to_string(facts)?)
        .bind(&facts.work_item_id)
        .bind(&facts.agent_execution_id)
        .bind(facts.run_id.to_string())
        .bind(&facts.stage_execution_id)
        .bind(facts.generation)
        .bind(self.layout.lifetime_label.to_string())
        .bind(self.layout.runtime_root.to_str())
        .bind(serde_json::to_string(&self.layout.controller)?)
        .fetch_optional(conn)
        .await?;
        let receipt = observed.ok_or(OutputError::Scope)?;
        ensure!(crate::evidence_spool::sha256_hex(receipt.as_bytes()) == *digest, OutputError::Scope);
        self.require_open()
    }
}
