use super::*;
use db::repos::workflow_outputs::{self, CommitOutputs};
use domain::ids::{AgentExecutionId, StageExecutionId};
use engine::workflow_bundle::{self, PreparedFileBundle};
use serde_json::{json, Value};
use std::collections::BTreeMap;

const OUTPUTS: [(&str, &str, &str); 3] = [
    (
        "proposal_current",
        "# Native proposal\n",
        "fe40faeb13f8d3e7daedb616a47d652bcab0daf084e3401ac7adc6f7c5518fde",
    ),
    (
        "proposal_revision_summary",
        r#"{"decision":"refined"}"#,
        "faf3b2fdd9ded0aa677b03488f6317e1e3fe9e1de22e3b09359f86da544b99fd",
    ),
    (
        "proposal_feedback_coverage",
        r#"{"coverage":"complete"}"#,
        "35abf5992f7cc51d1968a191d7268448a0a110f4166469f7213ffdfc76474555",
    ),
];

struct NativeResourceFixture {
    _directory: tempfile::TempDir,
    pool: sqlx::PgPool,
    server: McpServer,
    run: RunId,
    catalog: PreparedFileBundle,
}

impl NativeResourceFixture {
    async fn new() -> anyhow::Result<Self> {
        let pool = test_pool().await;
        let directory = tempfile::tempdir()?;
        let root = directory.path().canonicalize()?;
        let run = RunId::new();
        let stage = StageExecutionId::new().to_string();
        let agent = AgentExecutionId::new().to_string();
        let idea = make_idea(IdeaId::new());
        ideas::insert(&pool, &idea).await?;
        let mut stored = make_run(run, idea.id);
        stored.status = RunStatus::Running;
        stored.current_state = Some("refine".into());
        stored.workspace_root = root.join("source").display().to_string();
        std::fs::create_dir(&stored.workspace_root)?;
        stored.artifact_root = root.display().to_string();
        stored.chainworks_meta_root = Some(root.display().to_string());
        runs::insert(&pool, &stored).await?;
        sqlx::query("INSERT INTO stage_executions(id,run_id,stage_id,label,status,started_at) VALUES ($1,$2,'refine','Actual MCP file resource','running','now')")
            .bind(&stage).bind(run.to_string()).execute(&pool).await?;
        sqlx::query("INSERT INTO agent_executions(id,stage_execution_id,owner_id,agent_id,provider,status,started_at) VALUES ($1,$2,$3,'proposal_writer','fixture','running','now')")
            .bind(&agent).bind(&stage).bind(&stage).execute(&pool).await?;
        let names = OUTPUTS.map(|(name, _, _)| name);
        let payload = json!({
            "stage_execution_id":stage, "agent_id":"proposal_writer", "task_name":"refine_proposal",
            "task_inputs":[], "task_outputs":names, "workflow_output_generation":0,
            "workflow_output_execution":agent,"workflow_data_plane":"forge_api_v1",
            "p058_claimed":{"agent_execution_id":agent}
        });
        sqlx::query("INSERT INTO work_items(id,kind,payload_json,status,run_id,stage_id,created_at,scheduled_at) VALUES ($1,'invoke_agent',$2,'running',$3,'refine','now','now')")
            .bind(&agent).bind(payload.to_string()).bind(run.to_string()).execute(&pool).await?;
        sqlx::query("INSERT INTO artifact_source_generation_claims(run_id,owner_id,stage_execution_id,agent_execution_id,source_work_item_id,created_at,updated_at) VALUES ($1,$2,$2,$3,$3,'now','now')")
            .bind(run.to_string()).bind(&stage).bind(&agent).execute(&pool).await?;
        let outputs = OUTPUTS
            .into_iter()
            .map(|(name, body, _)| (name.to_owned(), body.to_owned()))
            .collect::<BTreeMap<_, _>>();
        let request = CommitOutputs {
            run_id: run,
            stage_execution_id: &stage,
            agent_execution_id: Some(&agent),
            expected_generation: 0,
            idempotency_key: "native-resource",
            inputs: &[],
            outputs: &outputs,
        };
        workflow_outputs::submit(&pool, &request).await?;
        let catalog =
            workflow_bundle::prepare_candidate(&pool, &stored, &stage, &agent, 0, &outputs, &root)
                .await?;
        let records = workflow_outputs::prepare(&pool, &request).await?;
        let mut tx =
            db::writer::begin_repository_transaction(&pool, "workflow_outputs.commit").await?;
        let generation = workflow_outputs::commit_prepared_tx(&mut tx, &records).await?;
        assert_eq!(generation, 1);
        workflow_bundle::accept_prepared_tx(&mut tx, &catalog, generation).await?;
        sqlx::query("UPDATE agent_executions SET status='completed',completed_at='now' WHERE id=$1")
            .bind(&agent)
            .execute(&mut **tx)
            .await?;
        sqlx::query("UPDATE work_items SET status='completed' WHERE id=$1")
            .bind(&agent)
            .execute(&mut **tx)
            .await?;
        tx.commit().await?;
        let server = McpServer::new(
            pool.clone(),
            make_command_handler(pool.clone()),
            auth::PrincipalTable::test_fixture(),
        )
        .with_boundary_policy(Arc::new(
            auth::boundary::BoundaryPolicy::from_embedded_with_mode(
                auth::boundary::PolicyMode::Enforce,
            )
            .map_err(anyhow::Error::msg)?,
        ));
        Ok(Self {
            _directory: directory,
            pool,
            server,
            run,
            catalog,
        })
    }

    async fn read(
        &self,
        version: &str,
        name: &str,
        principal: &auth::Principal,
    ) -> JsonRpcResponse {
        self.server.handle_request(JsonRpcRequest {
            jsonrpc:"2.0".into(), id:Some(json!(1)), method:"resources/read".into(),
            params:Some(json!({"uri":format!("chainworks://runs/{}/workflow-outputs/{version}/{name}",self.run)})),
        }, principal).await
    }
}

#[tokio::test]
async fn p114_mcp_native_resource_holds_accepted_generation_before_pointer_publication(
) -> anyhow::Result<()> {
    let f = NativeResourceFixture::new().await?;
    for (name, _, _) in OUTPUTS {
        for version in ["1", "latest"] {
            let response = f.read(version, name, &operator_principal()).await;
            assert!(response.error.is_some() && response.result.is_none(),
                "accepted native {name} must remain unavailable until its complete catalog is published: {response:?}");
        }
    }
    Ok(())
}

#[tokio::test]
async fn p114_mcp_native_resource_reads_catalog_when_api_bodies_are_unavailable(
) -> anyhow::Result<()> {
    let f = NativeResourceFixture::new().await?;
    workflow_bundle::publish_prepared(&f.pool, &f.catalog, 1).await?;
    // A snapshot frontier can advance without producing new proposal versions.
    // The exact URI keeps producer 1; latest reads it at snapshot frontier 2.
    let stage: String =
        sqlx::query_scalar("SELECT id FROM stage_executions WHERE run_id=$1 LIMIT 1")
            .bind(f.run.to_string())
            .fetch_one(&f.pool)
            .await?;
    let unrelated =
        BTreeMap::from([("later_metadata".to_owned(), "next workflow step".to_owned())]);
    assert_eq!(
        workflow_outputs::commit(
            &f.pool,
            &CommitOutputs {
                run_id: f.run,
                stage_execution_id: &stage,
                agent_execution_id: None,
                expected_generation: 1,
                idempotency_key: "later-frontier",
                inputs: &[],
                outputs: &unrelated,
            }
        )
        .await?,
        2
    );
    sqlx::query("UPDATE workflow_output_objects SET inline_body=NULL WHERE sha256 IN (SELECT sha256 FROM workflow_output_versions WHERE run_id=$1)")
        .bind(f.run.to_string()).execute(&f.pool).await?;
    for (name, body, sha256) in OUTPUTS {
        assert!(
            workflow_outputs::read_at(&f.pool, f.run, name, 1)
                .await
                .is_err(),
            "fixture must make the bypassed API body path unavailable"
        );
        for version in ["1", "latest"] {
            let response = f.read(version, name, &operator_principal()).await;
            assert!(
                response.error.is_none(),
                "native catalog must remain readable: {:?}",
                response.error
            );
            let payload = response.result.unwrap();
            let record: Value =
                serde_json::from_str(payload["contents"][0]["text"].as_str().unwrap())?;
            assert_eq!(record["content"], body);
            assert_eq!(record["sha256"], sha256);
            assert_eq!(record["generation"], 1);
            assert_eq!(
                record["snapshot_generation"],
                if version == "1" { 1 } else { 2 }
            );
        }
        let alias = f.read("2", name, &operator_principal()).await;
        assert_eq!(alias.error.as_ref().map(|error| error.code), Some(-32002));
        assert_eq!(
            alias.error.as_ref().map(|error| error.message.as_str()),
            Some("WORKFLOW_OUTPUT_NOT_FOUND"),
            "numeric URI must identify producer 1, not later snapshot 2: {alias:?}"
        );
        assert!(alias.result.is_none());
    }
    let mut restricted = operator_principal();
    restricted.run_scope = Some(vec![RunId::new().to_string()]);
    assert!(f
        .read("1", "proposal_current", &restricted)
        .await
        .error
        .is_some());
    assert!(f
        .read("1", "proposal_current", &observer_principal())
        .await
        .error
        .is_some());
    Ok(())
}
