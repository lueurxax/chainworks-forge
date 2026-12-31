//! One run that waits at an immutable approval, with accepted inputs.
#![allow(dead_code)]
use anyhow::Result;
use db::repos::{
    human_presentations::approvals as presentation,
    workflow_outputs::{self, CommitOutputs},
};
use serde_json::json;
use std::collections::BTreeMap;

pub const RUN: &str = "00000000-0000-4000-8000-000000000001";
pub const APPROVAL: &str = "00000000-0000-4000-8000-000000000002";
pub const GATE: &str = "00000000-0000-4000-8000-000000000003";
pub const PRODUCER: &str = "00000000-0000-4000-8000-000000000004";
pub const LEGACY_RUN: &str = "00000000-0000-4000-8000-000000000007";
pub const LEGACY_APPROVAL: &str = "00000000-0000-4000-8000-000000000008";

pub async fn add_legacy_request(pool: &sqlx::PgPool) -> Result<()> {
    sqlx::query("INSERT INTO ideas(id,title,body,created_at) VALUES ('00000000-0000-4000-8000-000000000006','Legacy','Legacy','2026-12-10T00:00:00Z')").execute(pool).await?;
    sqlx::query("INSERT INTO runs(id,idea_id,status,workflow_id,workflow_title,workspace_root,artifact_root,started_at,current_state) SELECT $1,'00000000-0000-4000-8000-000000000006','waiting_approval','wf','wf',workspace_root,artifact_root,started_at,'legacy_gate' FROM runs WHERE id=$2").bind(LEGACY_RUN).bind(RUN).execute(pool).await?;
    sqlx::query("INSERT INTO stage_executions(id,run_id,stage_id,label,status,stage_type,started_at) VALUES ('00000000-0000-4000-8000-000000000009',$1,'legacy_gate','Legacy','waiting_approval','manual_gate','2026-12-10T00:00:00Z')").bind(LEGACY_RUN).execute(pool).await?;
    sqlx::query("INSERT INTO approvals(id,run_id,stage_id,decision,requested_at) VALUES ($1,$2,'legacy_gate','requested','2026-12-10T00:00:00Z')").bind(LEGACY_APPROVAL).bind(LEGACY_RUN).execute(pool).await?;
    Ok(())
}

pub async fn fixture() -> Result<sqlx::PgPool> {
    fixture_mode(true).await
}

pub async fn fixture_mode(strict: bool) -> Result<sqlx::PgPool> {
    let pool = db::test_postgres::registered("").await?;
    request_fixture(&pool, strict).await?;
    Ok(pool)
}

/// A named store keeps its rows when the test closes and opens it again.
pub async fn stored_fixture(root: &std::path::Path, strict: bool) -> Result<sqlx::PgPool> {
    let pool = reopen(root).await?;
    request_fixture(&pool, strict).await?;
    Ok(pool)
}

pub async fn reopen(root: &std::path::Path) -> Result<sqlx::PgPool> {
    db::test_postgres::registered(&root.join("store").display().to_string()).await
}

async fn request_fixture(pool: &sqlx::PgPool, strict: bool) -> Result<()> {
    let ids = RequestIds { run: RUN, approval: APPROVAL, gate: GATE, producer: PRODUCER };
    add_request(pool, &ids, strict).await
}

/// Damage saved material below the command rules, the way storage loss would.
/// `part` names a manifest part, or the manifest itself.
pub async fn damage_saved(
    pool: &sqlx::PgPool,
    version: &str,
    part: Option<&str>,
    change: Damage,
) -> Result<()> {
    let Some(part) = part else {
        return damage_manifest(pool, version, change).await;
    };
    let saved = db::repos::human_presentations::read_manifest(pool, RUN.parse()?, version).await?;
    let part = saved.manifest.parts.iter().find(|p| p.id == part);
    let part = part.ok_or_else(|| anyhow::anyhow!("unknown part"))?;
    damage_object(&mut *pool.acquire().await?, &part.sha256, change).await
}

/// The manifest is part of its own row, so losing it leaves an empty value.
async fn damage_manifest(pool: &sqlx::PgPool, version: &str, change: Damage) -> Result<()> {
    let changed = sqlx::query(
        "UPDATE public.publication_guards SET facts=jsonb_set(facts,'{manifest_bytes}',
            to_jsonb('\\x'||CASE WHEN $2 THEN '' ELSE repeat('78',(length(facts->>'manifest_bytes')-2)/2) END))
         WHERE store_id=current_setting('chainworks.store_id')
           AND relation='record_human_presentations' AND facts->>'version_id'=$1",
    )
    .bind(version)
    .bind(change == Damage::Remove)
    .execute(pool)
    .await?
    .rows_affected();
    anyhow::ensure!(changed == 1, "the fixture did not reach the saved manifest");
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Damage {
    Remove,
    Replace,
}

pub async fn damage_object(
    conn: &mut sqlx::PgConnection,
    sha256: &str,
    change: Damage,
) -> Result<()> {
    let sql = match change {
        Damage::Remove => {
            "DELETE FROM public.publication_guards
             WHERE store_id=current_setting('chainworks.store_id')
               AND relation='record_human_file_chunks' AND facts->>'object_sha256'=$1"
        }
        // Same length, other bytes.
        Damage::Replace => {
            "UPDATE public.publication_guards
             SET facts=jsonb_set(facts,'{body}',to_jsonb('\\x'||repeat('78',(length(facts->>'body')-2)/2)))
             WHERE store_id=current_setting('chainworks.store_id')
               AND relation='record_human_file_chunks' AND facts->>'object_sha256'=$1"
        }
    };
    let changed = sqlx::query(sql).bind(sha256).execute(conn).await?.rows_affected();
    anyhow::ensure!(changed > 0, "the fixture did not reach the saved bytes");
    Ok(())
}

pub struct RequestIds<'a> {
    pub run: &'a str,
    pub approval: &'a str,
    pub gate: &'a str,
    pub producer: &'a str,
}

pub async fn set_strict_snapshot(
    pool: &sqlx::PgPool,
    run: &str,
    with_post_task: bool,
) -> Result<()> {
    let gate = "state_6_implementation_approval";
    let mut definition = json!({
        "workflow": {"id": "p116", "family": "p116", "execution": {"artifact_transport": "versioned_api"}}, "initial_state": gate,
        "states": {
            (gate): {"label":"Approval", "type":"manual_gate", "owner":"lead", "approval":"required",
                "presentation_contract":"immutable_v1", "inputs":presentation::REQUIRED_INPUTS,
                "transitions":[{"to":"done","when":"approval.granted == true"},{"to":"revise","when":"approval.rejected == true"}]},
            "done": {"label":"Approved","type":"end","owner":"lead"},
            "revise": {"label":"Revise","type":"end","owner":"lead"}
        }
    });
    if with_post_task {
        definition["states"][gate]["run_after_approval"] =
            json!({"sequence":[{"agent":"recorder", "task":"record_review", "outputs":["review_receipt"]}]});
    }
    let workflow = definition.to_string();
    let catalog = json!({
        "schema_version":1,
        "permission_profiles":{"ORCH":{}},
        "artifacts":{"review_receipt":"${CHAINWORKS_META_ROOT:-.chainworks}/review/receipt.json"},
        "contracts":{"LeadResolutionContract":{"format":"json","required_fields":["resolution_mode"]},
                     "review_receipt_v1":{"format":"json","required_fields":["recorded"]}},
        "backend_profiles":{"fixture":{"provider":"codex","model":"test-model"}},
        "agents":[
            {"id":"lead","system_role":"lead","backend_profile":"fixture","permission_profile":"ORCH",
             "lead_resolution_contract":"LeadResolutionContract","prompt":"Lead the run."},
            {"id":"recorder","backend_profile":"fixture","permission_profile":"ORCH","prompt":"Record the review.",
             "outputs":["review_receipt"],"output_contract":"review_receipt_v1"}
        ]
    }).to_string();
    sqlx::query(
        "UPDATE runs SET workflow_snapshot_json=$1, workflow_snapshot_hash=$2,
                catalog_snapshot_json=$3, catalog_snapshot_hash=$4 WHERE id=$5",
    )
    .bind(&workflow)
    .bind(domain::human_presentations::sha256(workflow.as_bytes()))
    .bind(&catalog)
    .bind(domain::human_presentations::sha256(catalog.as_bytes()))
    .bind(run)
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn add_request(
    pool: &sqlx::PgPool,
    ids: &RequestIds<'_>,
    strict: bool,
) -> Result<()> {
    let idea = uuid::Uuid::new_v4().to_string();
    sqlx::query("INSERT INTO ideas(id,title,body,created_at) VALUES ($1,'Idea','body','2026-12-10T00:00:00Z')")
        .bind(&idea)
        .execute(pool)
        .await?;
    sqlx::query("INSERT INTO runs(id,idea_id,status,workflow_id,workflow_title,workspace_root,artifact_root,started_at,current_state) VALUES ($1,$2,'waiting_approval','wf','wf','unused','unused','2026-12-10T00:00:00Z','state_6_implementation_approval')")
        .bind(ids.run).bind(&idea).execute(pool).await?;
    if strict {
        set_strict_snapshot(pool, ids.run, false).await?;
    }
    for (id, name, status) in [
        (ids.producer, "review", "completed"),
        (ids.gate, "state_6_implementation_approval", "waiting_approval"),
    ] {
        sqlx::query("INSERT INTO stage_executions(id,run_id,stage_id,label,status,stage_type,started_at) VALUES ($1,$2,$3,'Fixture',$4,'manual_gate','2026-12-10T00:00:00Z')")
            .bind(id).bind(ids.run).bind(name).bind(status).execute(pool).await?;
    }
    let accepted = |name: &str| match name {
        "proposal_current" => json!({"revision":1,"rollout_contract_v1":{
            "schema_version":"rollout_contract_v1","applicability":"not_applicable",
            "not_applicable_justification":"Presentation-only fixture."}})
        .to_string(),
        // The run detail reads this output as a JSON object.
        "proposal_decomposition_plan" => json!({"summary": format!("Accepted {name}")}).to_string(),
        _ => format!("Accepted {name}\n"),
    };
    let basis = presentation::REQUIRED_INPUTS.iter().map(|name| (name.to_string(), accepted(name))).collect();
    publish_for(pool, ids.run, ids.producer, 0, "basis", &basis).await?;
    sqlx::query("INSERT INTO approvals(id,run_id,stage_id,decision,requested_at) VALUES ($1,$2,'state_6_implementation_approval','requested','2026-12-10T00:00:00Z')")
        .bind(ids.approval).bind(ids.run).execute(pool).await?;
    Ok(())
}

pub async fn publish(
    pool: &sqlx::PgPool,
    generation: i64,
    key: &str,
    outputs: &BTreeMap<String, String>,
) -> Result<()> {
    publish_for(pool, RUN, PRODUCER, generation, key, outputs).await
}

pub async fn publish_for(
    pool: &sqlx::PgPool,
    run: &str,
    producer: &str,
    generation: i64,
    key: &str,
    outputs: &BTreeMap<String, String>,
) -> Result<()> {
    sqlx::query("UPDATE runs SET status='running',current_state='review' WHERE id=$1")
        .bind(run)
        .execute(pool)
        .await?;
    sqlx::query("UPDATE stage_executions SET status='running' WHERE id=$1")
        .bind(producer)
        .execute(pool)
        .await?;
    workflow_outputs::commit(
        pool,
        &CommitOutputs {
            run_id: run.parse::<uuid::Uuid>()?.into(),
            stage_execution_id: producer,
            agent_execution_id: None,
            expected_generation: generation,
            idempotency_key: key,
            inputs: &[],
            outputs,
        },
    )
    .await?;
    sqlx::query("UPDATE stage_executions SET status='completed' WHERE id=$1")
        .bind(producer)
        .execute(pool)
        .await?;
    sqlx::query("UPDATE runs SET status='waiting_approval',current_state='state_6_implementation_approval' WHERE id=$1").bind(run).execute(pool).await?;
    Ok(())
}

/// Take the command writers' database turn from outside. They queue behind each
/// other in memory, where a test cannot see the wait.
pub async fn hold_writers(
    pool: &sqlx::PgPool,
) -> Result<(sqlx::Transaction<'static, sqlx::Postgres>, i32)> {
    let mut held = pool.begin().await?;
    let owner = sqlx::query_scalar(
        "SELECT pg_backend_pid() FROM pg_advisory_xact_lock(hashtextextended($1,3))",
    )
    .bind(db::session_store::store_id(pool))
    .fetch_one(&mut *held)
    .await?;
    Ok((held, owner))
}

/// Wait until another connection of this store waits for `owner`.
pub async fn wait_for_blocked(pool: &sqlx::PgPool, owner: i32) -> Result<()> {
    tokio::time::timeout(std::time::Duration::from_secs(30), async {
        while !sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS(SELECT 1 FROM pg_stat_activity WHERE $1=ANY(pg_blocking_pids(pid)))",
        )
        .bind(owner)
        .fetch_one(pool)
        .await?
        {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        anyhow::Ok(())
    })
    .await?
}
