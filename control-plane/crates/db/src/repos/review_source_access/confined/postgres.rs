//! A scoped release is authorized and recorded against the same live policy,
//! provenance graph, work item and broker epoch. Sending bytes requires the
//! independent last-byte check in the broker.
use super::*;
use crate::{
    review_storage::StorageError,
    session_store::{
        authority::{guards, native::Tx},
        Store,
    },
};
use anyhow::ensure;
use serde_json::{json, Value};

async fn release(
    tx: &mut Tx,
    store: &Store,
    active: &ActiveWorkflowExecution,
    roots: &[SourceReference],
    record: Option<&ScopeRecord>,
) -> Result<(AuthorizationReceipt, Vec<SourceProvenance>, Option<String>)> {
    let facts = active.facts();
    let run = facts.run_id;
    let frontier = store.execution_confirmed();
    // Policy replacement and coupled transactions take the exclusive lock.
    // It must precede the graph walk even for prompts without explicit inputs.
    sqlx::query(
        "SELECT 1 FROM public.execution_frontiers f JOIN public.session_stores s USING(store_id)
        WHERE store_id=$1 AND f.applied_seq=$2 AND s.import_sha256=$3 FOR SHARE OF f,s",
    )
    .bind(&tx.id)
    .bind(frontier)
    .bind(&store.digest)
    .fetch_optional(&mut *tx.pg)
    .await?
    .ok_or(AccessError::StaleAuthorization)?;
    if let Some(record) = record {
        sqlx::query("SELECT 1 FROM public.publication_guards c
              JOIN public.publication_guards b ON b.store_id=c.store_id AND b.relation='execution_source_scopes'
                 AND b.identity=$2 AND b.facts->>'controller_epoch'=c.facts->>'epoch'
                 AND b.facts->>'state'='observed'
              WHERE c.store_id=$1 AND c.relation='execution_source_controller' AND c.identity='1'
              FOR SHARE OF c,b")
            .bind(&tx.id).bind(record.scope_id()).fetch_optional(&mut *tx.pg).await?
            .ok_or(AccessError::NotFound)?;
        sqlx::query("SELECT pg_advisory_xact_lock_shared(hashtextextended($1 || ':' || $2, 1))")
            .bind(&tx.id)
            .bind(run.to_string())
            .execute(&mut *tx.pg)
            .await?;
        sqlx::query(
            "SELECT 1 FROM public.work_items WHERE store_id=$1 AND id=$2 AND run_id=$3
                AND status='running' AND attempt_count=$4 FOR SHARE",
        )
        .bind(&tx.id)
        .bind(&facts.work_item_id)
        .bind(run.to_string())
        .bind(facts.attempt_count)
        .fetch_optional(&mut *tx.pg)
        .await?
        .ok_or(AccessError::NotFound)?;
        guards::active(
            tx,
            run,
            &facts.stage_execution_id,
            &facts.agent_execution_id,
            Some(record),
        )
        .await?;
    }
    active.require_owner(tx).await?;
    let (idea, version, rules) =
        search_postgres::bound_policy(&mut tx.pg, store, frontier, &run.to_string()).await?;
    ensure!(idea == facts.idea_id, AccessError::StaleAuthorization);
    let mut pg = search_postgres::PostgresGraph {
        conn: &mut tx.pg,
        store: &tx.id,
        idea,
        configured: rules.is_some(),
        storage_integrity: true,
        generation_batch: None,
        inputs:None,
    };
    let mut mission = pg.mission(run).await?;
    let mut delivered: Vec<SourceProvenance> = roots.iter().cloned().map(Into::into).collect();
    let seed = mission
        .provider_seed_graph(
            &mut GraphReader::Postgres(pg),
            run,
            &facts.stage_execution_id,
            &facts.stage_id,
            &facts.agent_id,
            &facts.agent_execution_id,
        )
        .await?;
    if let Some(seed) = seed.filter(|s| !delivered.contains(s)) {
        delivered.push(seed.clone());
    }
    let current = recipient(active);
    let checked =
        search_postgres::source_graph(&mut tx.pg, store, frontier, &current, &delivered).await?;
    ensure!(
        checked.receipt.policy_version == version
            && checked.idea == facts.idea_id
            && checked.policy["rules_json"].as_str() == rules.as_deref(),
        AccessError::StaleAuthorization
    );
    // Keep the exact hash/producing-generation check for every expansion and
    // resolved file mirror, after the complete denial walk.
    let versions: Vec<_> = checked
        .receipt
        .sources
        .iter()
        .filter_map(|s| match s {
            SourceProvenance::WorkflowOutput { source } => Some(source),
            _ => None,
        })
        .chain(checked.mirrors.iter())
        .collect();
    if !versions.is_empty() {
        let valid: bool = sqlx::query_scalar(
            "SELECT NOT EXISTS(
             SELECT 1 FROM jsonb_to_recordset($2::jsonb) AS wanted(
                 run_id TEXT,name TEXT,producing_generation BIGINT,source_sha256 TEXT)
             WHERE NOT EXISTS(SELECT 1 FROM public.workflow_output_versions v
                JOIN public.workflow_output_generations g USING(store_id,run_id,generation)
                WHERE v.store_id=$1 AND v.run_id=wanted.run_id AND v.name=wanted.name
                  AND v.generation=wanted.producing_generation AND v.sha256=wanted.source_sha256))",
        )
        .bind(&tx.id)
        .bind(serde_json::to_string(&versions)?)
        .fetch_one(&mut *tx.pg)
        .await?;
        ensure!(valid, StorageError::Integrity);
    }
    Ok((checked.receipt, delivered, rules))
}

pub(super) async fn preflight(
    mut tx: Tx,
    store: &Store,
    active: &ActiveWorkflowExecution,
    roots: &[SourceReference],
) -> Result<()> {
    release(&mut tx, store, active, roots, None).await?;
    tx.pg.rollback().await?;
    Ok(())
}

pub(super) async fn admit(
    mut tx: Tx,
    store: &Store,
    scope: &ScopeRecord,
    roots: &[SourceReference],
) -> Result<()> {
    let permit = scope.operation().await?;
    let (receipt, delivered, rules) =
        release(&mut tx, store, scope.active(), roots, Some(scope)).await?;
    let run = receipt.recipient.run_id().to_string();
    let id = uuid::Uuid::new_v4().to_string();
    let time = chrono::Utc::now().to_rfc3339();
    let recipient = serde_json::to_string(&receipt.recipient)?;
    let sources = serde_json::to_string(&delivered)?;
    let proof = if scope.admission.get().is_none() {
        Some(graph::proof(&mut tx, scope, &receipt, rules.as_deref()).await?)
    } else {
        None
    };
    let pin = proof
        .as_deref()
        .map(|body| {
            graph::seal(
                &id,
                &run,
                &recipient,
                receipt.policy_version,
                &sources,
                &time,
                body,
            )
        })
        .transpose()?;
    // The local historical consumer needs the identical order including ties.
    // Hold the allocator only for the insert and durable commit.
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1,6))")
        .bind(&tx.id)
        .execute(&mut *tx.pg)
        .await?;
    let order:i64=sqlx::query_scalar("SELECT 1+COALESCE(MAX((facts->>'admission_order')::BIGINT),0)
        FROM public.publication_guards WHERE store_id=$1 AND relation='control_review_source_release_admissions'")
        .bind(&tx.id).fetch_one(&mut *tx.pg).await?;
    let fact = json!({"admission_id":id,"run_id":run,"recipient_json":recipient,
        "policy_version":receipt.policy_version,"sources_json":sources,"admitted_at":time,
        "recipient_shape_valid":1,"confined_graph_json":proof,"admission_order":order});
    sqlx::query(
        "INSERT INTO public.publication_guards(store_id,relation,identity,facts)
          VALUES ($1,'control_review_source_release_admissions',$2,$3::jsonb)",
    )
    .bind(&tx.id)
    .bind(&id)
    .bind(fact.to_string())
    .execute(&mut *tx.pg)
    .await?;
    tx.commit_guarded(None, Some(permit)).await?;
    if let Some(pin) = pin {
        let _ = scope.admission.set((id, pin));
    }
    Ok(())
}
