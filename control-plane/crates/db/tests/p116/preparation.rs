use super::{damage, store, LOSE_BODY};
use anyhow::Result;
use db::repos::{
    human_presentations::{self as human, approvals as presentation},
    workflow_outputs::{self, CommitOutputs},
};
use domain::ids::RunId;
use serde_json::json;
use sqlx::PgPool;
use std::collections::BTreeMap;

const RUN: &str = "00000000-0000-4000-8000-000000000001";
const APPROVAL: &str = "00000000-0000-4000-8000-000000000002";
const GATE: &str = "00000000-0000-4000-8000-000000000003";
const PRODUCER: &str = "00000000-0000-4000-8000-000000000004";

async fn fixture() -> Result<PgPool> {
    let pool = store().await?;
    sqlx::query("INSERT INTO ideas(id,title,body,created_at) VALUES ('idea','Idea','body','2026-12-10T00:00:00Z')").execute(&pool).await?;
    let snapshot=json!({"states":{"state_6_implementation_approval":{"type":"manual_gate","presentation_contract":"immutable_v1","inputs":presentation::REQUIRED_INPUTS}}}).to_string();
    sqlx::query("INSERT INTO runs(id,idea_id,status,workflow_id,workflow_title,workspace_root,artifact_root,started_at,current_state,workflow_snapshot_json) VALUES ($1,'idea','waiting_approval','wf','wf','unused','unused','2026-12-10T00:00:00Z','state_6_implementation_approval',$2)")
        .bind(RUN).bind(snapshot).execute(&pool).await?;
    for (id, name, status) in [
        (PRODUCER, "review", "completed"),
        (GATE, "state_6_implementation_approval", "waiting_approval"),
    ] {
        sqlx::query("INSERT INTO stage_executions(id,run_id,stage_id,label,status,stage_type,started_at) VALUES ($1,$2,$3,'Fixture',$4,'manual_gate','2026-12-10T00:00:00Z')")
            .bind(id).bind(RUN).bind(name).bind(status).execute(&pool).await?;
    }
    publish(
        &pool,
        0,
        "basis",
        &presentation::REQUIRED_INPUTS
            .iter()
            .map(|name| (name.to_string(), format!("Accepted {name}\n")))
            .collect(),
    )
    .await?;
    sqlx::query("INSERT INTO approvals(id,run_id,stage_id,decision,requested_at) VALUES ($1,$2,'state_6_implementation_approval','requested','2026-12-10T00:00:00Z')")
        .bind(APPROVAL).bind(RUN).execute(&pool).await?;
    Ok(pool)
}
async fn publish(
    pool: &PgPool,
    generation: i64,
    key: &str,
    outputs: &BTreeMap<String, String>,
) -> Result<()> {
    publish_inputs(pool, generation, key, outputs, &[]).await
}
async fn publish_inputs(
    pool: &PgPool,
    generation: i64,
    key: &str,
    outputs: &BTreeMap<String, String>,
    inputs: &[String],
) -> Result<()> {
    sqlx::query("UPDATE runs SET status='running',current_state='review' WHERE id=$1")
        .bind(RUN)
        .execute(pool)
        .await?;
    sqlx::query("UPDATE stage_executions SET status='running' WHERE id=$1")
        .bind(PRODUCER)
        .execute(pool)
        .await?;
    workflow_outputs::commit(
        pool,
        &CommitOutputs {
            run_id: RUN.parse::<uuid::Uuid>()?.into(),
            stage_execution_id: PRODUCER,
            agent_execution_id: None,
            expected_generation: generation,
            idempotency_key: key,
            inputs,
            outputs,
        },
    )
    .await?;
    sqlx::query("UPDATE stage_executions SET status='completed' WHERE id=$1")
        .bind(PRODUCER)
        .execute(pool)
        .await?;
    sqlx::query("UPDATE runs SET status='waiting_approval',current_state='state_6_implementation_approval' WHERE id=$1").bind(RUN).execute(pool).await?;
    Ok(())
}

#[tokio::test]
async fn p116_refinement_keeps_historical_ancestry_but_requires_current_review_and_decomposition(
) -> Result<()> {
    let pool = fixture().await?;
    presentation::refresh_approval(&pool, APPROVAL).await?;
    let all = presentation::REQUIRED_INPUTS
        .iter()
        .map(|n| n.to_string())
        .collect::<Vec<_>>();
    let basis = vec![
        "proposal_current".into(),
        "proposal_review_summary".into(),
        "score_lift_backlog".into(),
    ];
    publish_inputs(
        &pool,
        1,
        "refine-2",
        &BTreeMap::from([("proposal_current".into(), "Proposal revision 2".into())]),
        &all,
    )
    .await?;
    assert_eq!(
        presentation::refresh_approval(&pool, APPROVAL)
            .await?
            .unwrap()
            .state,
        "preparing",
        "old review cannot authorize a new proposal"
    );
    publish_inputs(
        &pool,
        2,
        "review-2",
        &BTreeMap::from([
            (
                "proposal_review_summary".into(),
                "Review of revision 2".into(),
            ),
            ("score_lift_backlog".into(), "Risks for revision 2".into()),
        ]),
        &basis,
    )
    .await?;
    assert_eq!(
        presentation::refresh_approval(&pool, APPROVAL)
            .await?
            .unwrap()
            .state,
        "preparing",
        "old decomposition still refers to revision 1"
    );
    publish_inputs(
        &pool,
        3,
        "decompose-2",
        &BTreeMap::from([(
            "proposal_decomposition_plan".into(),
            "Scope for revision 2".into(),
        )]),
        &basis,
    )
    .await?;
    let current = presentation::refresh_approval(&pool, APPROVAL)
        .await?
        .unwrap();
    assert_eq!(
        current.state, "ready",
        "a valid refinement necessarily consumed previous versions of itself, review and backlog"
    );
    assert_eq!(current.request_version, 2);
    let saved =
        human::read_human_file(&pool, RUN.parse()?, current.version_id.as_deref().unwrap()).await?;
    assert_eq!(
        saved
            .manifest
            .inputs
            .iter()
            .find(|p| p.name == "proposal_current")
            .unwrap()
            .generation,
        2
    );
    Ok(())
}

#[tokio::test]
async fn p116_preparation_is_replayable_and_only_changed_pins_supersede() -> Result<()> {
    let pool = fixture().await?;
    let first = presentation::refresh_approval(&pool, APPROVAL)
        .await?
        .unwrap();
    assert_eq!(first.request_version, 1);
    assert_eq!(first.state, "ready");
    let run: RunId = RUN.parse::<uuid::Uuid>()?.into();
    let saved = human::read_human_file(&pool, run, first.version_id.as_deref().unwrap()).await?;
    assert_eq!(saved.manifest.inputs.len(), 4);
    assert_eq!(
        presentation::refresh_approval(&pool, APPROVAL)
            .await?
            .unwrap(),
        first
    );
    publish(
        &pool,
        1,
        "unrelated",
        &BTreeMap::from([("diagnostic".into(), "extra".into())]),
    )
    .await?;
    assert_eq!(
        presentation::refresh_approval(&pool, APPROVAL)
            .await?
            .unwrap(),
        first
    );
    publish(
        &pool,
        2,
        "new-backlog",
        &BTreeMap::from([("score_lift_backlog".into(), "Changed risk".into())]),
    )
    .await?;
    let second = presentation::refresh_approval(&pool, APPROVAL)
        .await?
        .unwrap();
    assert_eq!(second.request_version, 2);
    assert_ne!(second.version_id, first.version_id);
    assert_eq!(
        human::read_human_file(&pool, run, first.version_id.as_deref().unwrap())
            .await?
            .manifest_bytes,
        saved.manifest_bytes
    );
    assert_eq!(human::list_human_files(&pool, run).await?.len(), 2);
    Ok(())
}

#[tokio::test]
async fn p116_missing_input_and_corruption_never_become_actionable() -> Result<()> {
    let pool = fixture().await?;
    publish(
        &pool,
        1,
        "new-frontier",
        &BTreeMap::from([("diagnostic".into(), "extra".into())]),
    )
    .await?;
    sqlx::query("INSERT INTO workflow_output_absences(run_id,generation,name) VALUES ($1,2,'proposal_decomposition_plan')").bind(RUN).execute(&pool).await?;
    let pending = presentation::refresh_approval(&pool, APPROVAL)
        .await?
        .unwrap();
    assert_eq!(pending.state, "preparing");
    assert!(pending.version_id.is_none());
    assert_eq!(
        human::list_human_files(&pool, RUN.parse::<uuid::Uuid>()?.into())
            .await?
            .len(),
        0
    );
    // A separate fresh run publishes successfully, then loses saved bytes.
    let pool = fixture().await?;
    let ready = presentation::refresh_approval(&pool, APPROVAL)
        .await?
        .unwrap();
    let run: RunId = RUN.parse()?;
    let version = ready.version_id.unwrap();
    let saved = human::read_human_file(&pool, run, &version).await?;
    let part = saved.manifest.parts.iter().find(|p| p.id == "presentation").unwrap();
    damage(&pool, LOSE_BODY, &part.sha256).await?;
    let error = human::verify_material(&pool, run, &version).await.err().unwrap();
    assert!(format!("{error:#}").contains("PRESENTATION_UNAVAILABLE"), "{error:#}");
    Ok(())
}

#[tokio::test]
async fn p116_aggregate_budget_rejects_before_body_reads_or_writer_admission() -> Result<()> {
    use domain::human_presentations::PresentationError;
    let pool = fixture().await?;
    // Each accepted output fits. Four 9 MiB sources plus their generated text do not.
    let values = presentation::REQUIRED_INPUTS
        .iter()
        .map(|name| (name.to_string(), "a".repeat(9 << 20)))
        .collect();
    publish(&pool, 1, "large", &values).await?;
    drop(values);
    let digest: String = sqlx::query_scalar(
        "SELECT sha256 FROM workflow_output_versions WHERE run_id=$1 AND generation=2 LIMIT 1",
    )
    .bind(RUN)
    .fetch_one(&pool)
    .await?;
    // The refusal must come from metadata. The body is no longer readable.
    std::fs::remove_file(db::session_store::connection::objects(&pool)?.join(digest))?;
    let busy =
        db::writer::begin_repository_transaction(&pool, "human_presentations.refresh").await?;
    let outcome = tokio::time::timeout(
        std::time::Duration::from_secs(3),
        presentation::refresh_approval(&pool, APPROVAL),
    )
    .await;
    busy.commit().await?;
    let error = outcome
        .expect("over-budget metadata should reject while the writer is occupied")
        .unwrap_err();
    assert_eq!(
        error.downcast_ref::<PresentationError>(),
        Some(&PresentationError::InvalidManifest),
        "{error:#}"
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM human_presentations")
            .fetch_one(&pool)
            .await?,
        0
    );
    Ok(())
}

#[tokio::test]
async fn p116_competing_refreshes_publish_one_version_for_one_accepted_basis() -> Result<()> {
    let pool = fixture().await?;
    let (first, second) = tokio::try_join!(
        presentation::refresh_approval(&pool, APPROVAL),
        presentation::refresh_approval(&pool, APPROVAL)
    )?;
    assert_eq!(first, second);
    assert_eq!(first.unwrap().state, "ready");
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM human_presentations")
            .fetch_one(&pool)
            .await?,
        1
    );
    Ok(())
}

#[tokio::test]
async fn p116_equal_decision_times_select_the_highest_approval_id() -> Result<()> {
    const SECOND_APPROVAL: &str = "00000000-0000-4000-8000-000000000005";
    const DECIDED_AT: &str = "2026-12-10T01:02:03Z";
    let pool = fixture().await?;
    let run: RunId = RUN.parse::<uuid::Uuid>()?.into();
    let first = presentation::refresh_approval(&pool, APPROVAL)
        .await?
        .expect("first approval is ready");

    sqlx::query("INSERT INTO approvals(id,run_id,stage_id,decision,requested_at) VALUES ($1,$2,'state_6_implementation_approval','requested','2026-12-10T00:00:00Z')")
        .bind(SECOND_APPROVAL)
        .bind(RUN)
        .execute(&pool)
        .await?;
    let second = presentation::refresh_approval(&pool, SECOND_APPROVAL)
        .await?
        .expect("second approval is ready");

    for (approval_id, ready) in [(APPROVAL, &first), (SECOND_APPROVAL, &second)] {
        sqlx::query("INSERT INTO approval_presentation_decisions(approval_id,version_id,request_version,bundle_sha256,principal_id,caller_request_id,intent_sha256,decision,payload_json,journal_id,decided_at) VALUES ($1,$2,$3,$4,'operator',$5,repeat('a',64),'approve','{}','journal',$6)")
            .bind(approval_id)
            .bind(&ready.version_id)
            .bind(ready.request_version)
            .bind(&ready.bundle_sha256)
            .bind(format!("request-{approval_id}"))
            .bind(DECIDED_AT)
            .execute(&pool)
            .await?;
    }

    let binding = presentation::approved_proposal_binding(&pool, run)
        .await?
        .expect("approved proposal binding is present");
    assert_ne!(first.version_id, second.version_id);
    assert_eq!(Some(binding.1.as_str()), second.version_id.as_deref());
    assert_eq!(
        presentation::approved_proposal_binding(&pool, run).await?,
        Some(binding)
    );
    Ok(())
}

async fn set_snapshot_inputs(pool: &PgPool, inputs: &[String]) -> Result<()> {
    sqlx::query(
        "UPDATE runs SET workflow_snapshot_json=jsonb_set(workflow_snapshot_json::jsonb,
         '{states,state_6_implementation_approval,inputs}',$1::jsonb)::text WHERE id=$2",
    )
    .bind(serde_json::to_string(inputs)?)
    .bind(RUN)
    .execute(pool)
    .await?;
    Ok(())
}

fn required_inputs() -> Vec<String> {
    presentation::REQUIRED_INPUTS
        .iter()
        .map(|name| name.to_string())
        .collect()
}

async fn assert_invalid_snapshot(inputs: &[String]) -> Result<()> {
    use domain::human_presentations::PresentationError;

    let pool = fixture().await?;
    set_snapshot_inputs(&pool, inputs).await?;
    let error = presentation::refresh_approval(&pool, APPROVAL)
        .await
        .expect_err("invalid input list must fail before publication");
    assert_eq!(
        error.downcast_ref::<PresentationError>(),
        Some(&PresentationError::UnsupportedContract),
        "{error:#}"
    );
    let count: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM human_presentations WHERE approval_id=$1")
            .bind(APPROVAL)
            .fetch_one(&pool)
            .await?;
    assert_eq!(count, 0);
    Ok(())
}

#[tokio::test]
async fn p116_duplicate_persisted_strict_inputs_fail_as_an_invalid_contract() -> Result<()> {
    let mut inputs = required_inputs();
    inputs.push("proposal_current".into());
    assert_invalid_snapshot(&inputs).await
}

#[tokio::test]
async fn p116_reserved_presentation_input_fails_as_an_invalid_contract() -> Result<()> {
    let mut inputs = required_inputs();
    inputs.push("presentation".into());
    assert_invalid_snapshot(&inputs).await
}

#[tokio::test]
async fn p116_invalid_persisted_part_names_fail_before_publication() -> Result<()> {
    for name in [String::new(), "input\u{0007}".into(), "x".repeat(257)] {
        let mut inputs = required_inputs();
        inputs.push(name);
        assert_invalid_snapshot(&inputs).await?;
    }
    Ok(())
}

#[tokio::test]
async fn p116_valid_unavailable_inputs_wait_but_an_oversized_snapshot_is_rejected() -> Result<()> {
    let pool = fixture().await?;
    let mut inputs = required_inputs();
    inputs.push("é".repeat(128));
    inputs.extend((inputs.len()..32).map(|i| format!("extra_{i}")));
    set_snapshot_inputs(&pool, &inputs).await?;
    let pending = presentation::refresh_approval(&pool, APPROVAL)
        .await?
        .expect("valid contract must wait for missing outputs");
    assert_eq!(pending.state, "preparing");
    assert_eq!(pending.version_id, None);

    inputs.push("overflow".into());
    assert_invalid_snapshot(&inputs).await
}

#[tokio::test]
async fn p116_prepared_bytes_cannot_publish_after_pin_owner_or_decision_changes() -> Result<()> {
    use domain::human_presentations::PresentationError;
    let changes = [
        ("UPDATE workflow_output_versions SET sha256=(SELECT sha256 FROM workflow_output_versions WHERE name='score_lift_backlog') WHERE name='proposal_current'", false),
        ("UPDATE stage_executions SET status='completed' WHERE stage_id='state_6_implementation_approval'", false),
        ("UPDATE approvals SET decision='expired'", true),
    ];
    for (mutation, settled) in changes {
        let pool = fixture().await?;
        // Command writers wait for each other in memory. Holding their database
        // turn from outside makes the wait visible to PostgreSQL.
        let mut lock = pool.begin().await?;
        let owner: i32 = sqlx::query_scalar(
            "SELECT pg_backend_pid() FROM pg_advisory_xact_lock(hashtextextended($1,3))",
        )
        .bind(db::session_store::store_id(&pool))
        .fetch_one(&mut *lock)
        .await?;
        let refresh = presentation::refresh_approval(&pool, APPROVAL);
        tokio::pin!(refresh);
        let queued = async {
            while !sqlx::query_scalar::<_, bool>(
                "SELECT EXISTS(SELECT 1 FROM pg_stat_activity WHERE $1=ANY(pg_blocking_pids(pid)))",
            )
            .bind(owner)
            .fetch_one(&pool)
            .await?
            {
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
            anyhow::Ok(())
        };
        tokio::select! {
            _=&mut refresh => anyhow::bail!("refresh finished before the writer fence"),
            result=tokio::time::timeout(std::time::Duration::from_secs(30),queued)=>result??,
        };
        sqlx::query(mutation).execute(&mut *lock).await?;
        lock.commit().await?;
        let outcome = refresh.await;
        if settled {
            assert!(outcome?.unwrap().version_id.is_none());
        } else {
            assert_eq!(
                outcome.unwrap_err().downcast_ref::<PresentationError>(),
                Some(&PresentationError::VersionConflict)
            );
        }
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT count(*) FROM human_presentations")
                .fetch_one(&pool)
                .await?,
            0
        );
    }
    Ok(())
}

#[tokio::test]
async fn p116_gate_cannot_settle_without_the_decision_that_names_its_material() -> Result<()> {
    let pool = fixture().await?;
    let ready = presentation::refresh_approval(&pool, APPROVAL).await?.unwrap();
    for decision in ["granted", "rejected"] {
        let error = sqlx::query("UPDATE approvals SET decision=$1 WHERE id=$2")
            .bind(decision)
            .bind(APPROVAL)
            .execute(&pool)
            .await
            .unwrap_err();
        assert!(error.to_string().contains("PRESENTATION_CONTEXT_REQUIRED"), "{error}");
    }
    let command = domain::commands::ResolveApprovalCmd {
        run_id: RUN.parse()?,
        approval_id: APPROVAL.parse()?,
        stage_id: "state_6_implementation_approval".into(),
        decision: domain::commands::ApprovalResolutionDecision::Rejected,
        rationale: None,
        idempotency_key: None,
        request_id: Some("request-1".into()),
        request_version: Some(ready.request_version),
        bundle_sha256: ready.bundle_sha256.clone(),
    };
    let mut tx = db::writer::begin_repository_transaction(&pool, "test.decide").await?;
    let presentation::ResolutionBasis::Pending(basis) =
        presentation::resolution_basis_conn(&mut tx, &command, "operator", |_| true).await?
    else {
        anyhow::bail!("a new decision is not a replay")
    };
    assert_eq!(
        basis.admit(&command, &basis.verify(&pool, command.run_id).await?)?.to_string(),
        GATE
    );
    presentation::record_resolution_tx(&mut tx, &command, "operator", "journal-1").await?;
    // The recorded decision permits only its own outcome.
    assert!(sqlx::query("SAVEPOINT other").execute(&mut **tx).await.is_ok());
    assert!(sqlx::query("UPDATE approvals SET decision='granted' WHERE id=$1")
        .bind(APPROVAL)
        .execute(&mut **tx)
        .await
        .is_err());
    sqlx::query("ROLLBACK TO SAVEPOINT other").execute(&mut **tx).await?;
    sqlx::query("UPDATE approvals SET decision='rejected' WHERE id=$1")
        .bind(APPROVAL)
        .execute(&mut **tx)
        .await?;
    tx.commit().await?;

    let mut conn = pool.acquire().await?;
    assert!(matches!(
        presentation::resolution_basis_conn(&mut conn, &command, "operator", |_| true).await?,
        presentation::ResolutionBasis::Replay(journal) if journal == "journal-1"
    ));
    let mut changed = command.clone();
    changed.rationale = Some("other".into());
    for (candidate, principal, expected) in [
        (&changed, "operator", "IDEMPOTENCY_CONFLICT"),
        (&command, "peer", "APPROVAL_NOT_ACTIONABLE"),
    ] {
        let error = presentation::resolution_basis_conn(&mut conn, candidate, principal, |_| true)
            .await
            .err()
            .unwrap();
        assert!(format!("{error:#}").contains(expected), "{error:#}");
    }
    // A settled request keeps the version it was decided on.
    drop(conn);
    let before = presentation::readback(&pool, APPROVAL).await?;
    publish(&pool, 1, "later", &BTreeMap::from([("score_lift_backlog".into(), "Later".into())]))
        .await?;
    assert_eq!(presentation::refresh_approval(&pool, APPROVAL).await?, before);
    assert_eq!(before, Some(ready));
    Ok(())
}

#[tokio::test]
async fn p116_a_changed_input_reopens_preparation_and_queues_one_refresh() -> Result<()> {
    let pool = fixture().await?;
    presentation::refresh_approval(&pool, APPROVAL).await?;
    let queued = || async {
        sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM work_items WHERE run_id=$1 AND kind='advance_run' AND status='pending'",
        )
        .bind(RUN)
        .fetch_one(&pool)
        .await
    };
    let before = queued().await?;
    publish(&pool, 1, "unrelated", &BTreeMap::from([("diagnostic".into(), "extra".into())])).await?;
    assert_eq!(queued().await?, before, "an unrelated output leaves the request alone");
    publish(&pool, 2, "backlog", &BTreeMap::from([("score_lift_backlog".into(), "New".into())]))
        .await?;
    assert_eq!(queued().await?, before + 1);
    let waiting = presentation::readback(&pool, APPROVAL).await?.unwrap();
    assert_eq!((waiting.state.as_str(), waiting.request_version), ("preparing", 1));
    Ok(())
}
