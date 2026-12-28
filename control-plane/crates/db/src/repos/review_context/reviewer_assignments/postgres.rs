//! A reviewer may use an earlier pass only through its complete immutable
//! retry lineage. Dispatch normalizes legacy inline assignments first.
//! A run without the review contract routes reviewers dynamically and never
//! creates an assignment, so its retry proves the lineage alone.
use super::*;
use sqlx::PgConnection;

pub(crate) async fn verify_retry(
    pg: &mut PgConnection,
    store: &str,
    run: RunId,
    item: &str,
    payload: &Value,
    pass: &str,
) -> Result<()> {
    let role = field(payload, "agent_id")?;
    let frontier = payload["p060_input_generation"]
        .as_i64()
        .context("missing reviewer frontier")?;
    ensure!(
        payload.get(INLINE).is_none(),
        "reviewer assignment unavailable"
    );
    let reference: Option<ReviewerAssignmentReference> = match payload.get(REFERENCE) {
        Some(value) => Some(serde_json::from_value(value.clone())?),
        None => {
            let contract: Option<String> = sqlx::query_scalar(
                "SELECT facts->>'context_version' FROM public.publication_guards
                 WHERE store_id=$1 AND relation='runs' AND identity=$2
                   AND facts->'context_valid'='1'::JSONB AND facts ? 'context_version'",
            )
            .bind(store)
            .bind(run.to_string())
            .fetch_optional(&mut *pg)
            .await?
            .context("reviewer assignment unavailable")?;
            ensure!(contract.is_none(), "reviewer assignment unavailable");
            None
        }
    };
    if let Some(r) = &reference {
        ensure!(
            r.run_id == run
                && r.review_pass_id == pass
                && r.role_id == role
                && r.frontier == frontier,
            "reviewer assignment unavailable"
        );
    }
    let mut id = item.to_owned();
    let mut current = payload.clone();
    let mut visited = BTreeSet::new();
    loop {
        check_work(&current, run, role, frontier)?;
        ensure!(
            [
                "p060_input_record",
                "p060_plan_hash",
                "p060_binding_id",
                "stage_id"
            ]
            .iter()
            .all(|key| current[*key] == payload[*key]),
            "reviewer retry selection mismatch"
        );
        ensure!(visited.insert(id.clone()), "cyclic reviewer retry lineage");
        let Some(retry) = current.get("targeted_retry") else {
            break;
        };
        let source = field(retry, "source_work_item_id")?.to_owned();
        let source_stage = field(retry, "source_stage_execution_id")?.to_owned();
        let row:String=sqlx::query_scalar(
            "WITH guards AS NOT MATERIALIZED (
                 SELECT relation,identity,facts FROM public.publication_guards WHERE store_id=$1
             )
             SELECT w.payload_json FROM guards a
             JOIN public.work_items w ON w.store_id=$1 AND w.run_id=$2 AND w.id=$6 AND w.kind='invoke_agent'
             JOIN guards e ON e.relation='control_agent_executions' AND e.identity=$7
               AND e.facts->>'stage_execution_id'=$8 AND e.facts->>'agent_id'=$9
             JOIN guards s ON s.relation='control_stage_executions' AND s.identity=$8
               AND s.facts->>'run_id'=$2 AND s.facts->>'stage_id'=a.facts->>'stage_id'
             JOIN guards t ON t.relation='control_stage_executions' AND t.identity=$4
               AND t.facts->>'run_id'=$2 AND t.facts->>'stage_id'=a.facts->>'stage_id'
             JOIN guards c ON c.relation='control_artifact_source_generation_claims'
               AND c.facts->>'run_id'=$2 AND c.facts->>'source_work_item_id'=w.id
               AND c.facts->>'agent_execution_id'=e.identity AND c.facts->>'stage_execution_id'=s.identity
               AND c.facts->>'owner_kind'='stage_execution' AND c.facts->>'owner_id'=s.identity
             WHERE a.relation='control_retry_stage_execution_authorities' AND a.identity=$3
               AND a.facts->>'target_stage_execution_id'=$4 AND a.facts->>'run_id'=$2
               AND a.facts->>'entry_kind'='targeted_agent_retry' AND a.facts->>'source_invoke_work_item_id'=$5
               AND a.facts->>'source_agent_execution_id'=e.identity")
            .bind(store).bind(run.to_string()).bind(field(retry,"retry_authority_id")?)
            .bind(field(&current,"stage_execution_id")?).bind(&id).bind(&source)
            .bind(field(retry,"source_agent_execution_id")?).bind(&source_stage).bind(role)
            .fetch_optional(&mut *pg).await?.context("reviewer retry lineage unavailable")?;
        current = serde_json::from_str(&row)?;
        ensure!(
            field(&current, "stage_execution_id")? == source_stage,
            "reviewer retry lineage unavailable"
        );
        id = source;
    }
    ensure!(
        current["stage_execution_id"] == pass
            && current.get(INLINE).is_none()
            && current.get(REFERENCE) == payload.get(REFERENCE),
        "reviewer assignment unavailable"
    );
    let Some(r) = reference else {
        return Ok(());
    };
    ensure!(
        id == r.source_work_item_id,
        "reviewer assignment unavailable"
    );
    let value:String=sqlx::query_scalar(
        "SELECT b.facts->>'body_json' FROM public.publication_guards a
         JOIN public.publication_guards b ON b.store_id=a.store_id AND b.relation='control_review_assignment_bodies'
             AND b.facts->>'run_id'=$2 AND b.facts->>'review_pass_id'=$3
             AND (b.facts->>'frontier')::BIGINT=$4 AND b.facts->>'sha256'=$5
         WHERE a.store_id=$1 AND a.relation='control_review_assignment_bindings'
             AND a.facts->>'run_id'=$2 AND a.facts->>'review_pass_id'=$3
             AND (a.facts->>'frontier')::BIGINT=$4 AND a.facts->>'sha256'=$5
             AND a.facts->>'source_work_item_id'=$6 AND a.facts->>'role_id'=$7")
         .bind(store).bind(run.to_string()).bind(pass).bind(frontier).bind(&r.sha256)
         .bind(id).bind(role).fetch_optional(&mut *pg).await?.context("reviewer assignment unavailable")?;
    ensure!(
        sha256_hex(value.as_bytes()) == r.sha256,
        "reviewer assignment unavailable"
    );
    let body: ReviewScopeAssignment = serde_json::from_str(&value)?;
    assignment_sources(&body, run, pass, role)?;
    validate_prompt(field(payload, "prompt")?, &body)
}
