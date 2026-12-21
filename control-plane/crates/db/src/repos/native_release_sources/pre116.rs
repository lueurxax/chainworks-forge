//! Before migration 116, the P117 request hash committed every output name
//! and digest. Optional companion omissions came from the producing task's
//! declaration. Both must agree before crossing an intervening generation.
use super::workflow_outputs;
use anyhow::{ensure, Result};
use domain::ids::RunId;
use serde::Deserialize;
use sqlx::PgConnection;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Deserialize)]
struct Grant {
    task_inputs: Vec<String>,
    #[serde(default)]
    declared_outputs: Vec<Declaration>,
}

#[derive(Deserialize)]
struct Declaration {
    output_name: String,
    companion_output_name: Option<String>,
}

pub(super) async fn verify_unchanged(
    conn: &mut PgConnection,
    run: RunId,
    generation: i64,
    versions: &BTreeMap<String, i64>,
) -> Result<()> {
    let (stage, agent, base, inputs, expected): (String, Option<String>, i64, String, String) =
        sqlx::query_as(
            "SELECT stage_execution_id,agent_execution_id,base_generation,inputs_json,request_hash
         FROM workflow_output_generations WHERE run_id=$1 AND generation=$2",
        )
        .bind(run.to_string())
        .bind(generation)
        .fetch_one(&mut *conn)
        .await?;
    let outputs: Vec<(String, String)> = sqlx::query_as(
        "SELECT name,sha256 FROM workflow_output_versions WHERE run_id=$1 AND generation=$2",
    )
    .bind(run.to_string())
    .bind(generation)
    .fetch_all(&mut *conn)
    .await?;
    let hashes: BTreeMap<&str, String> = outputs
        .iter()
        .map(|(k, v)| (k.as_str(), v.clone()))
        .collect();
    let invalidates = |name: &str| versions.get(name).is_some_and(|from| *from < generation);
    ensure!(
        !hashes.is_empty() && !hashes.keys().any(|name| invalidates(name)),
        "intervening P117 publication replaced input"
    );
    let accepted_names: BTreeSet<String> = serde_json::from_str(&inputs)?;
    let accepted: BTreeSet<&str> = accepted_names.iter().map(String::as_str).collect();
    let fingerprint = |names: &BTreeSet<&str>| {
        workflow_outputs::publication_fingerprint(
            run,
            &stage,
            agent.as_deref(),
            base,
            names,
            &hashes,
        )
    };

    // Every omission recorded by P117 must continue to be honored, even if a
    // retained grant is incomplete. A missing omission row cannot revive an
    // older companion when its frozen declaration still proves the omission.
    let absences: Vec<String> = sqlx::query_scalar(
        "SELECT name FROM workflow_output_absences WHERE run_id=$1 AND generation=$2",
    )
    .bind(run.to_string())
    .bind(generation)
    .fetch_all(&mut *conn)
    .await?;
    ensure!(
        !absences.iter().any(|name| invalidates(name)),
        "P117 publication ended input visibility"
    );
    let mut explicit = accepted.clone();
    if let Some(agent) = agent.as_deref() {
        let grants:Vec<String>=sqlx::query_scalar(
            "SELECT w.payload_json FROM artifact_source_generation_claims c
             JOIN work_items w ON w.id=c.source_work_item_id AND w.run_id=c.run_id
             JOIN agent_executions a ON a.id=c.agent_execution_id AND a.stage_execution_id=c.stage_execution_id
             WHERE c.run_id=$1 AND c.owner_kind='stage_execution' AND c.owner_id=c.stage_execution_id
             AND c.stage_execution_id=$2 AND c.agent_execution_id=$3
             AND w.kind='invoke_agent' AND w.payload_json->>'$.workflow_output_execution'=a.id
             AND w.payload_json->>'$.stage_execution_id'=a.stage_execution_id AND w.payload_json->>'$.agent_id'=a.agent_id
             AND w.payload_json->>'$.workflow_output_generation'=$4 LIMIT 2")
            .bind(run.to_string()).bind(&stage).bind(agent).bind(base).fetch_all(&mut *conn).await?;
        let [grant] = grants.as_slice() else {
            anyhow::bail!("missing or ambiguous original P117 task declaration");
        };
        let grant: Grant = serde_json::from_str(grant)?;
        ensure!(
            !grant.declared_outputs.iter().any(|d| d
                .companion_output_name
                .as_deref()
                .is_some_and(invalidates)
                && hashes.contains_key(d.output_name.as_str())),
            "original P117 declaration ended input visibility"
        );
        for input in grant.task_inputs {
            ensure!(
                accepted.contains(input.as_str()),
                "P117 accepted input set contradicts its task"
            );
            explicit.remove(input.as_str());
        }
    }
    // P117 expanded the accepted read set with declared task inputs *after*
    // hashing the original request. Try only canonical input sets, and admit
    // one solely when its recomputed hash exactly matches the retained digest.
    ensure!(
        fingerprint(&accepted)? == expected
            || (explicit != accepted && fingerprint(&explicit)? == expected),
        "incomplete original P117 output commitment"
    );
    Ok(())
}
