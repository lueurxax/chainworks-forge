use std::sync::Arc;

use super::proof::GATE_CHECKS;
use super::*;
use db::writer::{register_shared_writer, DbWriter};
use domain::ids::{IdeaId, StageExecutionId};
use sqlx::PgPool;

async fn fixture() -> Result<(PgPool, Run, DateTime<Utc>)> {
    let pool = crate::pg_fixture::open("").await?;
    register_shared_writer(&pool, Arc::new(DbWriter::new(pool.clone()))).await?;
    let now = Utc::now();
    let run_id = RunId::new();
    let idea = IdeaId::new();
    let workflow = json!({"workflow":{"execution":{"artifact_transport":"versioned_api","proposal_repair":"targeted_v1"}}}).to_string();
    let catalog = "{}";
    sqlx::query("INSERT INTO ideas (id,title,body,created_at) VALUES ($1,'test','test',$2)")
        .bind(idea.to_string())
        .bind(now.to_rfc3339())
        .execute(&pool)
        .await?;
    sqlx::query("INSERT INTO runs (id,idea_id,status,workflow_id,workflow_title,workspace_root,artifact_root,started_at,workflow_snapshot_json,catalog_snapshot_json,workflow_snapshot_hash,catalog_snapshot_hash) VALUES ($1,$2,'running','wf','wf','x','x',$3,$4,$5,$6,$7)")
        .bind(run_id.to_string()).bind(idea.to_string()).bind(now.to_rfc3339())
        .bind(&workflow).bind(catalog).bind(digest(&workflow)).bind(digest(catalog))
        .execute(&pool).await?;
    let run = db::repos::runs::find_by_id(&pool, run_id).await?.unwrap();
    Ok((pool, run, now))
}

fn proof_for(run: &Run, now: DateTime<Utc>) -> (Receipt, Receipt) {
    let source = json!({
        "build_sha256": compiled_source_sha256(),
        "workflow_sha256": run.workflow_snapshot_hash,
        "catalog_sha256": run.catalog_snapshot_hash
    });
    let gates = GATE_CHECKS
        .into_iter()
        .map(|code| {
            (
                code.to_owned(),
                json!({"outcome": "pass", "artifact_sha256": "1".repeat(64)}),
            )
        })
        .collect::<serde_json::Map<_, _>>();
    let gate = Receipt::from_value(json!({
        "schema_version": "p114_behavioral_gate_receipt_v1",
        "source": source, "completed_at": now, "checks": gates,
    }));
    let arms = |link_full: bool| {
        json!({
            "links": {"duration_ms":900, "full":link_full, "coverage_valid":true,"evidence_sha256":"a".repeat(64)},
            "retained": {"duration_ms":700, "full":false, "coverage_valid":true,"evidence_sha256":"b".repeat(64)},
            "new_reviewer": {"duration_ms":1050, "full":true, "coverage_valid":true,"evidence_sha256":"c".repeat(64)},
            "text_criterion": {"duration_ms":800, "full":true, "coverage_valid":true,"evidence_sha256":"d".repeat(64)},
            "targeted": {"duration_ms":850, "full":true, "coverage_valid":true,"evidence_sha256":"e".repeat(64)}
        })
    };
    let case = |kind: &str, link_full| {
        json!({
            "defect_kind":kind, "input_sha256":"d".repeat(64), "arms":arms(link_full)
        })
    };
    let trial = Receipt::from_value(json!({
        "schema_version": "p114_matched_trial_receipt_v1",
        "source": source, "completed_at": now,
        "protocol_sha256":"b".repeat(64),"blind_grades_sha256":"c".repeat(64),
        "primary":{
            "P070-R14": case("rollout_schema", true),
            "P070-R4": case("format", false),
            "P106-R5": case("coverage", true)
        },
        "failed_baseline":case("legacy",false),
        "held_out":{"held-out-01":case("binding",true), "held-out-02":case("allowlist",true)}
    }));
    (gate, trial)
}

impl Receipt {
    fn from_value(value: Value) -> Self {
        let body = value.to_string();
        Self {
            sha256: digest(&body),
            body,
        }
    }
}

fn operator() -> auth::Principal {
    let mut operator = auth::Principal::new("test-admin", auth::PrincipalClass::Operator);
    operator
        .tool_capabilities
        .insert(auth::CapabilityToolId::P114RolloutManage);
    operator
}

async fn freeze(pool: &PgPool, run: &Run, now: DateTime<Utc>) -> Result<Admission> {
    let mut tx = pool.begin().await?;
    let record = freeze_admission_tx(&mut tx, run, now).await?.unwrap();
    tx.commit().await?;
    Ok(record)
}

#[tokio::test]
async fn opted_in_run_is_held_without_qualifying_receipts() -> Result<()> {
    let (pool, run, now) = fixture().await?;
    let admission = freeze(&pool, &run, now).await?;
    assert!(!admission.released());
    assert!(require_frozen_repair(&pool, &run, now).await.is_err());
    let json = readback(&pool, run.id, "mcp").await?.unwrap();
    assert_eq!(json["backend_decision"], "hold");
    assert_eq!(
        json["failure_reasons"][0],
        "p114_behavioral_gate_or_trial_evidence_missing"
    );
    assert_eq!(store::metrics(&pool, None).await?.p114_hold_total, 1);
    Ok(())
}

#[tokio::test]
async fn proof_must_be_current_digest_bound_and_substantively_positive() -> Result<()> {
    let (pool, run, now) = fixture().await?;
    let (gate, trial) = proof_for(&run, now);
    let expired = proof_for(&run, now - chrono::Duration::days(31));
    assert!(install(&pool, &operator(), 0, &expired.0, &expired.1, now)
        .await
        .is_err());
    let mut tampered = trial.clone();
    tampered.body.push(' ');
    assert!(install(&pool, &operator(), 0, &gate, &tampered, now)
        .await
        .is_err());
    let mut negative: Value = serde_json::from_str(&trial.body)?;
    negative["primary"]["P070-R4"]["arms"]["targeted"]["full"] = json!(false);
    assert!(install(
        &pool,
        &operator(),
        0,
        &gate,
        &Receipt::from_value(negative),
        now
    )
    .await
    .is_err());
    install(&pool, &operator(), 0, &gate, &trial, now).await?;
    sqlx::query("UPDATE p114_rollout_policies SET gate_receipt=gate_receipt||' ' WHERE revision=1")
        .execute(&pool)
        .await?;
    let decision = freeze(&pool, &run, now).await?;
    assert_eq!(decision.status, "tamper_detected");
    assert!(!decision.released());
    Ok(())
}

#[tokio::test]
async fn disable_fences_new_runs_while_admitted_run_and_accepted_history_remain() -> Result<()> {
    let (pool, run, now) = fixture().await?;
    let (gate, trial) = proof_for(&run, now);
    assert_eq!(install(&pool, &operator(), 0, &gate, &trial, now).await?, 1);
    let enrolled = freeze(&pool, &run, now).await?;
    assert!(enrolled.released());

    let stage = StageExecutionId::new().to_string();
    sqlx::query("INSERT INTO stage_executions (id,run_id,stage_id,label,status,started_at) VALUES ($1,$2,'refine','Refine','running',$3)")
        .bind(&stage).bind(run.id.to_string()).bind(now.to_rfc3339()).execute(&pool).await?;
    let versions =
        std::collections::BTreeMap::from([("proposal_current".into(), "accepted".into())]);
    let generation = db::repos::workflow_outputs::commit(
        &pool,
        &db::repos::workflow_outputs::CommitOutputs {
            run_id: run.id,
            stage_execution_id: &stage,
            agent_execution_id: None,
            expected_generation: 0,
            idempotency_key: "existing-publication",
            inputs: &[],
            outputs: &versions,
        },
    )
    .await?;

    let mut scoped = operator();
    scoped.run_scope = Some(vec![run.id.to_string()]);
    assert!(disable(&pool, &scoped, 1, now).await.is_err());
    assert!(disable(&pool, &operator(), 0, now).await.is_err());
    assert_eq!(disable(&pool, &operator(), 1, now).await?, 2);
    require_frozen_repair(&pool, &run, now + chrono::Duration::days(90)).await?;
    let kept = db::repos::workflow_outputs::read_at(&pool, run.id, "proposal_current", generation)
        .await?
        .unwrap();
    assert_eq!(kept.content, "accepted");

    let new_id = RunId::new();
    sqlx::query("INSERT INTO runs (id,idea_id,status,workflow_id,workflow_title,workspace_root,artifact_root,started_at,workflow_snapshot_json,catalog_snapshot_json,workflow_snapshot_hash,catalog_snapshot_hash)
        SELECT $1,idea_id,status,workflow_id,workflow_title,workspace_root,artifact_root,started_at,workflow_snapshot_json,catalog_snapshot_json,workflow_snapshot_hash,catalog_snapshot_hash
        FROM runs WHERE id=$2")
        .bind(new_id.to_string()).bind(run.id.to_string()).execute(&pool).await?;
    let new_run = db::repos::runs::find_by_id(&pool, new_id).await?.unwrap();
    let held = freeze(&pool, &new_run, now).await?;
    assert!(!held.released());
    assert_eq!(held.enable_revision, 2);
    assert_eq!(store::admission(&pool, run.id).await?.unwrap(), enrolled);
    Ok(())
}


#[tokio::test]
async fn p114_promotion_guard_requires_two_distinct_heldout_defect_kinds() -> Result<()> {
    for variant in ["one_case", "same_kind"] {
        let (pool, run, now) = fixture().await?;
        let (gate, trial) = proof_for(&run, now);
        let mut bad: Value = serde_json::from_str(&trial.body)?;
        if variant == "one_case" {
            bad["held_out"].as_object_mut().unwrap().remove("held-out-02");
        } else {
            bad["held_out"]["held-out-02"]["defect_kind"] = json!("binding");
        }
        assert!(install(&pool, &operator(), 0, &gate, &Receipt::from_value(bad), now).await.is_err(),
            "promotion must reject {variant}");
        assert!(!freeze(&pool, &run, now).await?.released());
    }
    Ok(())
}

#[tokio::test]
async fn p114_promotion_guard_preserves_retained_full_results_and_coverage() -> Result<()> {
    for variant in ["full", "coverage", "failed_baseline"] {
        let (pool, run, now) = fixture().await?;
        let (gate, trial) = proof_for(&run, now);
        let mut bad: Value = serde_json::from_str(&trial.body)?;
        let arm = if variant == "failed_baseline" { &mut bad["failed_baseline"]["arms"] }
            else { &mut bad["primary"]["P070-R14"]["arms"] };
        arm["links"]["full"] = json!(false);
        arm["targeted"]["full"] = json!(false);
        if variant != "coverage" {
            arm["retained"]["full"] = json!(true);
        } else {
            arm["links"]["coverage_valid"] = json!(false);
            arm["retained"]["coverage_valid"] = json!(true);
            arm["targeted"]["coverage_valid"] = json!(false);
        }
        assert!(install(&pool, &operator(), 0, &gate, &Receipt::from_value(bad), now).await.is_err(),
            "a faster aggregate and another improvement cannot excuse lost retained {variant}");
        assert!(!freeze(&pool, &run, now).await?.released());
    }
    Ok(())
}
