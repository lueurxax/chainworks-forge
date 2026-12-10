use std::{collections::BTreeMap, sync::Arc};

use anyhow::Result;
use db::repos::workflow_outputs::{self as outputs, CommitOutputs, OutputError};
use db::writer::{register_shared_writer, DbWriter};
use domain::ids::{AgentExecutionId, IdeaId, RunId, StageExecutionId};
use serde_json::json;
use sqlx::SqlitePool;

struct Execution {
    run: RunId,
    stage: String,
    agent: String,
}

impl Execution {
    async fn seed(pool: &SqlitePool) -> Result<Self> {
        let run = RunId::new();
        let idea = IdeaId::new().to_string();
        let stage = StageExecutionId::new().to_string();
        sqlx::query("INSERT INTO ideas (id,title,body,created_at) VALUES (?,'test','test','now')")
            .bind(&idea)
            .execute(pool)
            .await?;
        sqlx::query("INSERT INTO runs (id,idea_id,status,workflow_id,workflow_title,workspace_root,artifact_root,started_at,current_state)
                     VALUES (?,?,'running','wf','wf','unused','unused','now','review')")
            .bind(run.to_string()).bind(idea).execute(pool).await?;
        sqlx::query("INSERT INTO stage_executions (id,run_id,stage_id,label,status,started_at) VALUES (?,?,'review','review','running','now')")
            .bind(&stage).bind(run.to_string()).execute(pool).await?;
        let mut exec = Self {
            run,
            stage,
            agent: String::new(),
        };
        exec.agent = exec.new_agent(pool, "review", 0).await?;
        Ok(exec)
    }

    async fn new_agent(&self, pool: &SqlitePool, task: &str, generation: i64) -> Result<String> {
        let agent = AgentExecutionId::new().to_string();
        sqlx::query("INSERT INTO agent_executions (id,stage_execution_id,owner_id,agent_id,provider,status,started_at) VALUES (?,?,?,'fred','test','running','now')")
            .bind(&agent).bind(&self.stage).bind(&self.stage).execute(pool).await?;
        let payload = json!({
            "task_name":task, "agent_id":"fred", "stage_execution_id": self.stage,
            "task_inputs": ["backlog"], "task_outputs": ["a", "b"],
            "declared_outputs": [{"output_name":"a","companion_output_name":"human"}],
            "workflow_output_generation":generation, "workflow_output_execution":agent,
            "workflow_data_plane":"forge_api_v1", "p058_claimed":{"agent_execution_id":agent}
        });
        sqlx::query("INSERT INTO work_items (id,kind,payload_json,status,run_id,stage_id,created_at,scheduled_at) VALUES (?,'invoke_agent',?,'running',?,'review','now','now')")
            .bind(&agent).bind(payload.to_string()).bind(self.run.to_string()).execute(pool).await?;
        sqlx::query("INSERT INTO artifact_source_generation_claims
            (run_id,owner_id,stage_execution_id,agent_execution_id,source_work_item_id,created_at,updated_at)
            VALUES (?1,?2,?2,?3,?3,'now','now')")
            .bind(self.run.to_string()).bind(&self.stage).bind(&agent).execute(pool).await?;
        Ok(agent)
    }

    fn request<'a>(
        &'a self,
        key: &'a str,
        expected: i64,
        data: &'a BTreeMap<String, String>,
    ) -> CommitOutputs<'a> {
        CommitOutputs {
            run_id: self.run,
            stage_execution_id: &self.stage,
            agent_execution_id: Some(&self.agent),
            expected_generation: expected,
            idempotency_key: key,
            inputs: &[],
            outputs: data,
        }
    }

    fn system_request<'a>(
        &'a self,
        key: &'a str,
        expected: i64,
        data: &'a BTreeMap<String, String>,
    ) -> CommitOutputs<'a> {
        CommitOutputs {
            agent_execution_id: None,
            ..self.request(key, expected, data)
        }
    }
}

fn values(data: &[(&str, &str)]) -> BTreeMap<String, String> {
    data.iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

async fn pool(url: &str) -> Result<SqlitePool> {
    let pool = db::pool::create_pool(url).await?;
    register_shared_writer(&pool, Arc::new(DbWriter::new(pool.clone()))).await?;
    Ok(pool)
}

#[tokio::test]
async fn snapshot_bundle_cas_idempotency_scope_and_transaction_rollback() -> Result<()> {
    let pool = pool("sqlite::memory:").await?;
    let e = Execution::seed(&pool).await?;
    let other = Execution::seed(&pool).await?;
    let first = values(&[("a", "first"), ("b", "second")]);
    let next = values(&[("a", "next")]);
    let sibling = values(&[("backlog", "revised")]);
    assert_eq!(
        outputs::commit(&pool, &e.system_request("k", 0, &first)).await?,
        1
    );
    assert_eq!(
        outputs::commit(&pool, &e.system_request("parallel", 0, &sibling)).await?,
        2
    );
    assert_eq!(
        outputs::commit(&pool, &e.system_request("k", 0, &first)).await?,
        1
    );
    assert!(matches!(
        outputs::commit(&pool, &e.system_request("k", 0, &next))
            .await
            .unwrap_err()
            .downcast_ref(),
        Some(OutputError::IdempotencyConflict)
    ));
    let mut stale = e.system_request("stale-input", 1, &next);
    let inputs = vec!["backlog".to_owned()];
    stale.inputs = &inputs;
    assert!(matches!(
        outputs::commit(&pool, &stale)
            .await
            .unwrap_err()
            .downcast_ref(),
        Some(OutputError::GenerationConflict)
    ));
    let mut wrong = other.system_request("cross-stage", 0, &first);
    wrong.stage_execution_id = &e.stage;
    assert!(matches!(
        outputs::commit(&pool, &wrong)
            .await
            .unwrap_err()
            .downcast_ref(),
        Some(OutputError::Scope)
    ));
    assert!(outputs::read_at(&pool, other.run, "a", 0).await?.is_none());
    assert!(outputs::read_at(&pool, e.run, "a", 3).await.is_err());
    let race_a = e.system_request("race-a", 2, &next);
    let race_b = e.system_request("race-b", 2, &next);
    let (a, b) = tokio::join!(
        outputs::commit(&pool, &race_a),
        outputs::commit(&pool, &race_b)
    );
    assert_eq!(a.is_ok() as usize + b.is_ok() as usize, 1);
    assert!(matches!(
        a.err().or(b.err()).unwrap().downcast_ref(),
        Some(OutputError::GenerationConflict)
    ));
    assert_eq!(
        outputs::read_at(&pool, e.run, "a", 1)
            .await?
            .unwrap()
            .content,
        "first"
    );
    assert_eq!(
        outputs::read_at(&pool, e.run, "a", 3)
            .await?
            .unwrap()
            .content,
        "next"
    );
    assert_eq!(
        outputs::read_at(&pool, e.run, "b", 3)
            .await?
            .unwrap()
            .generation,
        1
    );
    // Interrupt after earlier rows of the same bundle have been written.
    sqlx::query("CREATE TRIGGER reject_test_output BEFORE INSERT ON workflow_output_versions WHEN NEW.name = 'b' BEGIN SELECT RAISE(ABORT, 'rejected fixture'); END")
        .execute(&pool).await?;
    assert!(
        outputs::commit(&pool, &e.system_request("rejected", 3, &first))
            .await
            .is_err()
    );
    assert_eq!(outputs::current_generation(&pool, e.run).await?, 3);
    assert_eq!(
        outputs::read_at(&pool, e.run, "a", 3)
            .await?
            .unwrap()
            .content,
        "next"
    );
    Ok(())
}

#[tokio::test]
async fn waiting_gate_requires_the_current_attempts_grant_at_dispatch_and_settlement() -> Result<()>
{
    let pool = pool("sqlite::memory:").await?;
    let e = Execution::seed(&pool).await?;
    let run = e.run.to_string();
    let outputs = values(&[("a", "receipt")]);
    let req = e.request("release", 0, &outputs);
    sqlx::query("UPDATE runs SET status='waiting_approval', workflow_snapshot_json=? WHERE id=?")
        .bind(json!({"workflow":{"execution":{"artifact_transport":"versioned_api"}}}).to_string())
        .bind(&run)
        .execute(&pool)
        .await?;
    sqlx::query("UPDATE stage_executions SET stage_type='manual_gate', status='waiting_approval' WHERE id=?")
        .bind(&e.stage).execute(&pool).await?;
    sqlx::query("INSERT INTO approvals(id,run_id,stage_id,decision,requested_at) VALUES ('approval',?,'review','requested','now')")
        .bind(&run).execute(&pool).await?;
    sqlx::query("UPDATE stage_executions SET status='running' WHERE id=?")
        .bind(&e.stage)
        .execute(&pool)
        .await?;

    let dispatch = || async {
        outputs::verify_dispatch_basis(
            &mut *pool.acquire().await?,
            e.run,
            &e.stage,
            &e.agent,
            0,
            &[],
        )
        .await
    };
    assert!(matches!(
        dispatch().await.unwrap_err().downcast_ref(),
        Some(OutputError::Scope)
    ));
    sqlx::query("UPDATE approvals SET decision='granted', decided_at='now' WHERE id='approval'")
        .execute(&pool)
        .await?;
    dispatch().await?;
    outputs::submit(&pool, &req).await?;

    // A replacement may be enqueued while the old native adapter is still alive.
    // Its approval belongs to a different stage execution even with identical timestamps.
    let new_stage = StageExecutionId::new().to_string();
    sqlx::query("INSERT INTO stage_executions (id,run_id,stage_id,label,status,stage_type,started_at,attempt_number)
                VALUES (?,?,'review','review','waiting_approval','manual_gate','now',2)")
        .bind(&new_stage).bind(&run).execute(&pool).await?;
    assert!(matches!(
        dispatch().await.unwrap_err().downcast_ref(),
        Some(OutputError::Scope)
    ));
    sqlx::query("INSERT INTO approvals(id,run_id,stage_id,decision,requested_at) VALUES ('retry',?,'review','requested','now')")
        .bind(&run).execute(&pool).await?;
    sqlx::query("UPDATE approvals SET decision='granted', decided_at='now' WHERE id='retry'")
        .execute(&pool)
        .await?;
    assert!(matches!(
        outputs::commit(&pool, &req)
            .await
            .unwrap_err()
            .downcast_ref(),
        Some(OutputError::Scope)
    ));
    assert_eq!(outputs::current_generation(&pool, e.run).await?, 0);

    let mut retry = Execution {
        run: e.run,
        stage: new_stage,
        agent: String::new(),
    };
    retry.agent = retry.new_agent(&pool, "release", 0).await?;
    sqlx::query("UPDATE stage_executions SET status='running' WHERE id=?")
        .bind(&retry.stage)
        .execute(&pool)
        .await?;
    let req = retry.request("retry-release", 0, &outputs);
    outputs::submit(&pool, &req).await?;
    sqlx::query("UPDATE runs SET cancellation_requested_at='now' WHERE id=?")
        .bind(&run)
        .execute(&pool)
        .await?;
    assert!(matches!(
        outputs::commit(&pool, &req)
            .await
            .unwrap_err()
            .downcast_ref(),
        Some(OutputError::Scope)
    ));
    sqlx::query("UPDATE runs SET cancellation_requested_at=NULL WHERE id=?")
        .bind(&run)
        .execute(&pool)
        .await?;
    assert_eq!(outputs::commit(&pool, &req).await?, 1);
    Ok(())
}

#[tokio::test]
async fn upgrade_binds_only_unambiguous_preexisting_gate_requests() -> Result<()> {
    let pool = pool("sqlite::memory:").await?;
    let e = Execution::seed(&pool).await?;
    let run = e.run.to_string();
    sqlx::query("DROP TRIGGER bind_workflow_gate_approval_attempt")
        .execute(&pool)
        .await?;
    sqlx::query("DROP TABLE workflow_gate_approval_attempts")
        .execute(&pool)
        .await?;
    sqlx::query("UPDATE runs SET status='waiting_approval', workflow_snapshot_json=? WHERE id=?")
        .bind(json!({"workflow":{"execution":{"artifact_transport":"versioned_api"}}}).to_string())
        .bind(&run)
        .execute(&pool)
        .await?;
    sqlx::query(
        "UPDATE stage_executions SET stage_type='manual_gate', status='waiting_approval',
                 started_at='2026-01-01T00:01:00Z' WHERE id=?",
    )
    .bind(&e.stage)
    .execute(&pool)
    .await?;
    sqlx::query(
        "INSERT INTO approvals(id,run_id,stage_id,requested_at) VALUES
                ('unambiguous',?1,'review','2026-01-01T00:02:00Z'),
                ('ambiguous',?1,'review','2026-01-01T00:04:00Z')",
    )
    .bind(&run)
    .execute(&pool)
    .await?;
    sqlx::query("INSERT INTO stage_executions(id,run_id,stage_id,label,status,stage_type,started_at,attempt_number)
                 VALUES (?,?,'review','review','waiting_approval','manual_gate','2026-01-01T00:03:00Z',2)")
        .bind(StageExecutionId::new().to_string()).bind(&run).execute(&pool).await?;
    let damaged = Execution::seed(&pool).await?;
    let damaged_run = damaged.run.to_string();
    sqlx::query("UPDATE runs SET status='waiting_approval', workflow_snapshot_json=(SELECT workflow_snapshot_json FROM runs WHERE id=?) WHERE id=?")
        .bind(&run).bind(&damaged_run).execute(&pool).await?;
    sqlx::query("UPDATE stage_executions SET stage_type='manual_gate',started_at='2026-01-01T00:01:00Z' WHERE id=?")
        .bind(&damaged.stage).execute(&pool).await?;
    sqlx::query("INSERT INTO stage_executions(id,run_id,stage_id,label,status,stage_type,started_at,attempt_number)
                 VALUES (?,?,'review','review','failed','manual_gate','damaged date',2)")
        .bind(StageExecutionId::new().to_string()).bind(&damaged_run).execute(&pool).await?;
    sqlx::query("INSERT INTO approvals(id,run_id,stage_id,requested_at) VALUES ('missing-window',?,'review','2026-01-01T00:02:00Z')")
        .bind(&damaged_run).execute(&pool).await?;
    sqlx::raw_sql(include_str!(
        "../migrations/108_workflow_gate_approval_attempts.sql"
    ))
    .execute(&pool)
    .await?;
    let bound: Vec<(String, String)> = sqlx::query_as(
        "SELECT approval_id,stage_execution_id FROM workflow_gate_approval_attempts",
    )
    .fetch_all(&pool)
    .await?;
    assert_eq!(bound, vec![("unambiguous".into(), e.stage)]);
    Ok(())
}

#[tokio::test]
async fn publication_rechecks_claim_and_cancellation_and_versions_optional_absence() -> Result<()> {
    let pool = pool("sqlite::memory:").await?;
    let mut e = Execution::seed(&pool).await?;
    let original = values(&[("a", "first"), ("human", "original companion")]);
    assert_eq!(
        outputs::commit(&pool, &e.request("initial", 0, &original)).await?,
        1
    );
    e.agent = e.new_agent(&pool, "review", 1).await?;
    let revised = values(&[("a", "revised")]);
    let req = e.request("update", 1, &revised);
    outputs::submit(&pool, &req).await?;
    let prepared = outputs::prepare(&pool, &req).await?;
    sqlx::query(
        "UPDATE artifact_source_generation_claims SET superseding_work_item_id='replacement'
                 WHERE agent_execution_id=?",
    )
    .bind(&e.agent)
    .execute(&pool)
    .await?;
    for reason in ["superseded", "cancelled"] {
        if reason == "cancelled" {
            sqlx::query(
                "UPDATE artifact_source_generation_claims SET superseding_work_item_id=NULL
                         WHERE agent_execution_id=?",
            )
            .bind(&e.agent)
            .execute(&pool)
            .await?;
            sqlx::query("UPDATE runs SET cancellation_requested_at='now' WHERE id=?")
                .bind(e.run.to_string())
                .execute(&pool)
                .await?;
        }
        let mut tx =
            db::writer::begin_repository_transaction(&pool, "workflow_outputs.commit").await?;
        let error = outputs::commit_prepared_tx(&mut tx, &prepared)
            .await
            .unwrap_err();
        assert!(
            matches!(error.downcast_ref(), Some(OutputError::Scope)),
            "{reason}"
        );
        tx.rollback().await?;
        assert_eq!(outputs::current_generation(&pool, e.run).await?, 1);
    }
    sqlx::query("UPDATE runs SET cancellation_requested_at=NULL WHERE id=?")
        .bind(e.run.to_string())
        .execute(&pool)
        .await?;
    assert_eq!(outputs::commit(&pool, &req).await?, 2);
    assert_eq!(
        outputs::read_at(&pool, e.run, "human", 1)
            .await?
            .unwrap()
            .content,
        "original companion"
    );
    assert!(outputs::read_at(&pool, e.run, "human", 2).await?.is_none());
    let unrelated = values(&[("unrelated", "new")]);
    let mut stale = e.system_request("stale-companion-read", 1, &unrelated);
    let inputs = vec!["human".to_owned()];
    stale.inputs = &inputs;
    let error = outputs::commit(&pool, &stale).await.unwrap_err();
    assert!(matches!(
        error.downcast_ref(),
        Some(OutputError::GenerationConflict)
    ));
    let restore = values(&[("human", "new companion")]);
    assert_eq!(
        outputs::commit(&pool, &e.system_request("restore", 2, &restore)).await?,
        3
    );
    assert_eq!(
        outputs::read_at(&pool, e.run, "human", 3)
            .await?
            .unwrap()
            .content,
        "new companion"
    );
    Ok(())
}

#[tokio::test]
async fn private_submission_is_fenced_to_claim_preserved_across_restart_and_hash_checked(
) -> Result<()> {
    let temp = tempfile::tempdir()?;
    let db = temp.path().join("state.sqlite");
    let url = format!("sqlite://{}?mode=rwc", db.display());
    let db_pool = pool(&url).await?;
    let e = Execution::seed(&db_pool).await?;
    let large = "α".repeat(16_384);
    let data = values(&[("a", &large), ("human", "optional companion")]);
    let req = e.request("draft-key", 0, &data);
    let unknown = values(&[("someone-elses-output", "x")]);
    assert!(matches!(
        outputs::submit(&db_pool, &e.request("unknown", 0, &unknown))
            .await
            .unwrap_err()
            .downcast_ref(),
        Some(OutputError::Undeclared)
    ));
    assert!(outputs::submit(&db_pool, &e.request("future", 7, &data))
        .await
        .is_err());
    outputs::submit(&db_pool, &req).await?;
    assert!(outputs::read_at(&db_pool, e.run, "a", 0).await?.is_none());
    assert!(
        outputs::read_submission(&db_pool, e.run, "other-stage", &e.agent)
            .await?
            .is_none()
    );
    let inline: Option<Vec<u8>> =
        sqlx::query_scalar("SELECT inline_body FROM workflow_output_objects WHERE size_bytes = ?")
            .bind(large.len() as i64)
            .fetch_one(&db_pool)
            .await?;
    assert!(inline.is_none());
    db::writer::shared_writer_for(&db_pool)
        .await
        .unwrap()
        .shutdown()
        .await;
    db_pool.close().await;
    let db_pool = pool(&url).await?;
    let draft = outputs::read_submission(&db_pool, e.run, &e.stage, &e.agent)
        .await?
        .unwrap();
    assert_eq!(draft.outputs, data);
    let next = e.new_agent(&db_pool, "review", 0).await?;
    assert_eq!(
        outputs::latest_submission_for_task(&db_pool, e.run, "review", "fred", "review", &next)
            .await?
            .unwrap()
            .agent_execution_id,
        e.agent
    );
    assert!(
        outputs::latest_submission_for_task(&db_pool, e.run, "review", "fred", "other", &next)
            .await?
            .is_none()
    );
    assert_eq!(outputs::commit(&db_pool, &req).await?, 1);
    sqlx::query("UPDATE agent_executions SET status = 'completed' WHERE id = ?")
        .bind(&e.agent)
        .execute(&db_pool)
        .await?;
    outputs::submit(&db_pool, &req).await?;
    assert_eq!(outputs::commit(&db_pool, &req).await?, 1);
    assert!(
        outputs::submit(&db_pool, &e.request("draft-key", 0, &unknown))
            .await
            .is_err()
    );
    let accepted = outputs::read_at(&db_pool, e.run, "a", 1).await?.unwrap();
    assert_eq!(accepted.content, large);
    let objects = temp.path().join("state.sqlite.workflow-objects");
    assert_eq!(std::fs::read_dir(&objects)?.count(), 1);
    std::fs::write(objects.join(accepted.sha256), "x".repeat(large.len()))?;
    let err = outputs::read_at(&db_pool, e.run, "a", 1).await.unwrap_err();
    assert!(matches!(err.downcast_ref(), Some(OutputError::Corrupt)));
    Ok(())
}

#[tokio::test]
async fn native_release_prefix_on_provider_submit_remains_readable() -> Result<()> {
    use db::repos::review_source_access::{self,Recipient};
    let pool=pool("sqlite::memory:").await?;
    let e=Execution::seed(&pool).await?;
    // The provider submission key is caller-controlled. Only its actual native
    // producer identity can create the extra release dependencies.
    sqlx::query("UPDATE work_items SET payload_json=json_set(payload_json,'$.task_inputs',json_array()) WHERE id=?")
        .bind(&e.agent).execute(&pool).await?;
    let record=values(&[("a","ordinary provider output"),("b","other declared output")]);
    let req=e.request("release:caller-chosen",0,&record);
    outputs::submit(&pool,&req).await?;
    assert_eq!(outputs::commit(&pool,&req).await?,1);
    let source=review_source_access::workflow_reference_at(&pool,e.run,"a",1).await?;
    let recipient=Recipient::Principal{run_id:e.run,principal_id:"provider-output-reader".into()};
    review_source_access::authorize_sources(&pool,&recipient,&[source.into()]).await?;
    assert_eq!(outputs::read_at(&pool,e.run,"a",1).await?.unwrap().content,"ordinary provider output");
    Ok(())
}
