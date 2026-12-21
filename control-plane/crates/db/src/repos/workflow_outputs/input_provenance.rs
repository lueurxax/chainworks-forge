//! Input kinds are derived at acceptance from the engine's active claimed task,
//! never from a field submitted by a provider or a wrapper's content.
use std::collections::BTreeSet;

use anyhow::Result;
use serde_json::json;
use sqlx::PgConnection;

use super::{submissions::TaskPayload, CommitOutputs};

pub(super) async fn record_tx(
    conn: &mut PgConnection,
    request: &CommitOutputs<'_>,
    generation: i64,
    inputs: &BTreeSet<&str>,
    task: Option<&TaskPayload>,
) -> Result<()> {
    let iteration: i64 =
        sqlx::query_scalar("SELECT iteration FROM stage_executions WHERE id=$1 AND run_id=$2")
            .bind(request.stage_execution_id)
            .bind(request.run_id.to_string())
            .fetch_one(&mut *conn)
            .await?;
    for name in inputs {
        let visible: Option<(i64,String)> = sqlx::query_as("SELECT v.generation,v.sha256 FROM workflow_output_versions v WHERE v.run_id=$1 AND v.name=$2 AND v.generation<=$3 AND NOT EXISTS(SELECT 1 FROM workflow_output_absences a WHERE a.run_id=v.run_id AND a.name=v.name AND a.generation>v.generation AND a.generation<=$3) ORDER BY v.generation DESC LIMIT 1")
            .bind(request.run_id.to_string()).bind(name).bind(request.expected_generation).fetch_optional(&mut *conn).await?;
        let declared = task.is_some_and(|task| task.task_inputs.iter().any(|input| input == name));
        let (kind, source_generation, source_sha256, basis) = if let Some((version, hash)) = visible
        {
            (
                "workflow_output",
                Some(version),
                Some(hash),
                json!({"input_generation":request.expected_generation}),
            )
        } else if declared && matches!(*name, "input.idea" | "idea") {
            let (idea_id,title,body): (String,String,String) = sqlx::query_as("SELECT i.id,i.title,i.body FROM runs r JOIN ideas i ON i.id=r.idea_id WHERE r.id=$1")
                .bind(request.run_id.to_string()).fetch_one(&mut *conn).await?;
            // This digest identifies the accepted seed definition, not an
            // invented workflow output version or a provider content receipt.
            let digest =
                crate::evidence_spool::sha256_hex(&serde_json::to_vec(&(&idea_id, &title, &body))?);
            (
                "inline_idea",
                None,
                Some(digest),
                json!({"kind":"declared_initial_idea","idea_id":idea_id,"task_name":task.map(|task|&task.task_name)}),
            )
        } else if declared
            && iteration == 1
            && task.is_some_and(|task| task.task_name.starts_with("dynamic_review_"))
            && matches!(
                *name,
                "proposal_feedback_coverage" | "reviewer_scope_plan" | "score_lift_backlog"
            )
        {
            (
                "absent_first_review",
                None,
                None,
                json!({"kind":"first_review_observation","iteration":iteration,"task_name":task.map(|task|&task.task_name)}),
            )
        } else {
            (
                "missing_required",
                None,
                None,
                json!({"input_generation":request.expected_generation}),
            )
        };
        sqlx::query("INSERT INTO workflow_output_input_provenance(run_id,generation,name,kind,source_generation,source_sha256,basis_json) VALUES($1,$2,$3,$4,$5,$6,$7)")
            .bind(request.run_id.to_string()).bind(generation).bind(name).bind(kind)
            .bind(source_generation).bind(source_sha256).bind(serde_json::to_string(&basis)?)
            .execute(&mut *conn).await?;
    }
    Ok(())
}
