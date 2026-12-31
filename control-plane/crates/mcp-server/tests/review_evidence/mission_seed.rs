use super::*;
use db::repos::review_source_access::{self as access, Recipient, SourceProvenance};

async fn provision_worktree(f: &Fixture, run: &domain::run::Run, title: &str) -> Result<()> {
    for args in [
        vec!["init", "-b", "main"],
        vec![
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "commit",
            "--allow-empty",
            "-m",
            "initial",
        ],
    ] {
        anyhow::ensure!(
            std::process::Command::new("git")
                .current_dir(f.root.path())
                .args(args)
                .output()?
                .status
                .success(),
            "temporary repository creation failed"
        );
    }
    let tree = engine::worktree::WorktreeProvisioner::provision(
        &run.workspace_root,
        f.run,
        title,
        Some("main"),
    )
    .await?;
    db::repos::runs::update_worktree_fields(
        &f.pool,
        f.run,
        &tree.worktree_root,
        &tree.base_branch,
        &tree.base_revision,
        &tree.target_branch,
    )
    .await?;
    Ok(())
}

async fn admit_repo_session(
    f: &Fixture,
    run: &domain::run::Run,
    task: &workflow::plan::CompiledTask,
    payload: &Value,
    producer: &str,
    recipient: &Recipient,
) -> Result<()> {
    use engine::session::{fingerprint, policy};
    assert!(task.agent.worktree_write_enabled);
    assert_eq!(task.agent.worktree_strategy.as_deref(), Some("meta_only"));
    let request: acp::ExecutionRequest = serde_json::from_value(json!({
        "run_id": f.run, "stage_id": run.current_state, "stage_execution_id":f.stage,
        "agent_id":task.agent.agent_id, "agent_execution_id":producer, "provider":task.agent.provider,
        "workspace_root":run.workspace_root,"worktree_root":run.worktree_root,"prompt":payload["prompt"],
        "worktree_write_enabled":task.agent.worktree_write_enabled,"worktree_strategy":task.agent.worktree_strategy,
    }))?;
    let cwd = request.execution_root()?;
    assert_eq!(cwd, run.workspace_root);
    let owner = fingerprint::invocation_owner_key(&fingerprint::InvocationOwnerKeyInput {
        run_id: &f.run.to_string(),
        agent_id: &request.agent_id,
        stage_lineage_id: &request.stage_id,
        task_name: &task.task_name,
        owner_execution_lineage_id: &f.stage,
    });
    let session = policy::ensure_policy(
        &f.pool,
        policy::SessionPolicyInput {
            run_id: f.run.to_string(),
            agent_id: request.agent_id.clone(),
            provider: request.provider.clone(),
            model: "fixture".into(),
            working_directory: cwd.into(),
            workspace_mode: "write_enabled".into(),
            session_reuse_scope: task.agent.session_reuse_scope.clone(),
            session_family_id: task.agent.session_family_id.clone(),
            invocation_owner_key: owner,
            binding_fingerprint: db::evidence_spool::sha256_hex(request.prompt.as_bytes()),
        },
    )
    .await?;
    db::repos::agent_executions::update_session_policy(
        &f.pool,
        producer.parse()?,
        Some(&session.lineage.id),
        Some(&session.generation.id),
        None,
        Some(&session.generation.invocation_owner_key),
        None,
        None,
    )
    .await?;
    db::repos::artifact_contracts::update_source_generation_claim_session(
        &f.pool,
        &domain::artifact_contracts::ArtifactSourceGenerationClaimKey {
            run_id: f.run,
            owner_kind: domain::mediation::OwnerKind::StageExecution,
            owner_id: f.stage.clone(),
            stage_execution_id: Some(f.stage.parse()?),
            agent_execution_id: producer.parse()?,
            source_work_item_id: producer.into(),
        },
        Some(&session.generation.id),
    )
    .await?;
    access::admit_provider_request(&f.pool, recipient, &[], request.worktree_root.as_deref())
        .await?;
    Ok(())
}

#[tokio::test]
async fn p113_provider_mission_seed_survives_history_and_sources_file_and_record_reads(
) -> Result<()> {
    let repo = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
    let workflow_path = repo.join("examples/workflows/workflow.yaml");
    let catalog_path = repo.join("examples/agents/agents.yaml");
    let workflow_path = workflow_path.to_str().unwrap();
    let catalog_path = catalog_path.to_str().unwrap();
    let current =
        workflow::compiler::compile_for_new_run_v1(workflow_path, catalog_path)?.into_plan();
    // Genuine legacy catalogs carry inline skills and no compiler-owned mission extension.
    let mut previous: Value = serde_json::from_str(&current.catalog_snapshot_json)?;
    previous
        .as_object_mut()
        .unwrap()
        .remove("chainworks_compiled");
    previous["catalog_snapshot_format_version"] = json!(1);
    for (_, skill) in previous["skills"].as_object_mut().unwrap() {
        if skill["type"] == "external_skill" {
            skill["type"] = json!("inline_skill");
            skill["description"] = json!("Historical inline procedure.");
            skill.as_object_mut().unwrap().remove("path");
        }
    }
    let legacy = workflow::compiler::compile_from_snapshot_json(
        &current.workflow_snapshot_json,
        &previous.to_string(),
        catalog_path,
    )?;
    assert!(legacy.mission_context_version.is_none());
    let mut optional_workflow: Value = serde_json::from_str(&current.workflow_snapshot_json)?;
    // This historical worktree accepts a name absent from the versioned
    // catalog. Preserve its file contract independently of shipped defaults.
    optional_workflow["workflow"]["execution"]["artifact_transport"] = json!("files");
    let writer = &mut optional_workflow["states"]["state_2_proposal_drafted"]["run"]["sequence"][0];
    writer["inputs"] = json!(["public_reference"]);
    writer["outputs"] = json!(["memo"]);
    let optional = workflow::compiler::compile_from_snapshot_json(
        &optional_workflow.to_string(),
        &previous.to_string(),
        catalog_path,
    )?;
    for (profile, plan) in [
        ("historical", &current),
        ("current", &current),
        ("legacy", &legacy),
        ("legacy_later_worktree", &optional),
        ("legacy_worktree_history", &legacy),
        ("legacy_worktree_current", &legacy),
    ] {
        let f = Fixture::new().await?;
        let mut run = db::repos::runs::find_by_id(&f.pool, f.run).await?.unwrap();
        let marker = "private operator mission quotation";
        sqlx::query("UPDATE ideas SET title='Confidential Draft Nimbus',body=$1 WHERE id=$2")
            .bind(marker)
            .bind(run.idea_id.to_string())
            .execute(&f.pool)
            .await?;
        sqlx::query("UPDATE runs SET status='running',workflow_snapshot_json=$1,workflow_snapshot_hash=$2,catalog_snapshot_json=$3,catalog_snapshot_hash=$4 WHERE id=$5")
            .bind(&plan.workflow_snapshot_json).bind(&plan.workflow_snapshot_hash).bind(&plan.catalog_snapshot_json).bind(&plan.catalog_snapshot_hash).bind(f.run.to_string()).execute(&f.pool).await?;
        let idea = db::repos::ideas::find_by_id(&f.pool, run.idea_id)
            .await?
            .unwrap();
        let later_tree = profile == "legacy_later_worktree";
        let owner = profile == "historical";
        let reader = profile == "legacy_worktree_current";
        let worktree = profile.starts_with("legacy_worktree");
        let (stage, actor) = match profile {
            "legacy" => ("state_7_implementation_started", "lead_orchestrator"),
            "legacy_later_worktree" => ("state_2_proposal_drafted", "proposal_writer"),
            "legacy_worktree_current" => ("state_9_implementation_reviewed", "security_checker"),
            _ => ("state_7_implementation_started", "code_writer"),
        };
        let task_state = &plan.states[stage];
        let task = task_state
            .tasks
            .iter()
            .find(|t| t.agent.agent_id == actor)
            .unwrap();
        assert!(!task
            .inputs
            .iter()
            .any(|name| name == "input.idea" || name == "idea"));
        let state = if owner {
            &plan.states["state_3_initial_proposal_approval"]
        } else {
            task_state
        };
        let role = if owner {
            &state.owner.agent_id
        } else {
            &task.agent.agent_id
        };
        sqlx::query("UPDATE runs SET current_state=$1 WHERE id=$2")
            .bind(&state.id)
            .bind(f.run.to_string())
            .execute(&f.pool)
            .await?;
        sqlx::query("UPDATE stage_executions SET stage_id=$1 WHERE id=$2")
            .bind(&state.id)
            .bind(&f.stage)
            .execute(&f.pool)
            .await?;
        let mut original_prompt = String::new();
        if worktree {
            provision_worktree(&f, &run, &idea.title).await?;
            run = db::repos::runs::find_by_id(&f.pool, f.run).await?.unwrap();
        }
        if plan.mission_context_version.is_none() {
            original_prompt =
                engine::orchestrator::build_task_prompt(task, plan, &run, Some(&idea), None, None)?;
        }
        let quote = if worktree {
            let header = if reader {
                "Implementation worktree root: "
            } else {
                "Worktree root: "
            };
            let path = original_prompt
                .lines()
                .find_map(|line| line.strip_prefix(header))
                .expect("engine-rendered worktree header");
            assert_eq!(Some(path), run.worktree_root.as_deref());
            assert!(path.contains("confidential-draft-nimbus"));
            path.to_owned()
        } else if profile == "legacy" || later_tree {
            assert!(original_prompt
                .lines()
                .any(|line| line == format!("Workspace root: {}", run.workspace_root)));
            "independent original".to_owned()
        } else {
            let prompt = if owner {
                engine::agent_mission_context::finalize_owner_prompt_v1(
                    plan,
                    &run,
                    state,
                    &idea,
                    "owner task",
                )?
            } else {
                engine::agent_mission_context::finalize_task_prompt_v1(
                    plan,
                    &run,
                    state,
                    task,
                    &idea,
                    "ordinary task",
                )?
            };
            let start = prompt
                .find(marker)
                .expect("compiler generated the canonical mission quotation");
            prompt[start..start + marker.len()].to_owned()
        };
        let producer = domain::ids::AgentExecutionId::new().to_string();
        sqlx::query("INSERT INTO agent_executions(id,stage_execution_id,owner_id,agent_id,provider,status,started_at) VALUES($1,$2,$2,$3,'codex_acp','running','2026-12-09T00:00:00Z')")
            .bind(&producer).bind(&f.stage).bind(role).execute(&f.pool).await?;
        let recipient = Recipient::Agent {
            run_id: f.run,
            stage_execution_id: f.stage.clone(),
            role_id: role.clone(),
            agent_execution_id: producer.clone(),
        };
        let base = f.publish(0, "public_reference", "public").await
            .map_err(|e| e.context(format!("mission reference in {profile}")))?;
        let inputs = if owner {
            vec![]
        } else {
            vec!["public_reference".to_string()]
        };
        let payload = json!({"prompt":original_prompt,"worktree_write_enabled":task.agent.worktree_write_enabled,"task_name":task.task_name,"agent_id":role,"stage_execution_id":f.stage,"task_inputs":inputs,"task_outputs":["memo"],"workflow_output_generation":base,"workflow_output_execution":producer,"workflow_data_plane":"forge_api_v1","p058_claimed":{"agent_execution_id":producer}});
        sqlx::query("INSERT INTO work_items(id,kind,payload_json,status,run_id,stage_id,created_at,scheduled_at) VALUES($1,'invoke_agent',$2,'running',$3,$4,'now','now')")
            .bind(&producer).bind(payload.to_string()).bind(f.run.to_string()).bind(&state.id).execute(&f.pool).await?;
        sqlx::query("INSERT INTO artifact_source_generation_claims(run_id,owner_id,stage_execution_id,agent_execution_id,source_work_item_id,created_at,updated_at) VALUES($1,$2,$2,$3,$3,'now','now')")
            .bind(f.run.to_string()).bind(&f.stage).bind(&producer).execute(&f.pool).await?;
        if later_tree {
            run = db::repos::runs::find_by_id(&f.pool, f.run).await?.unwrap();
            assert_eq!(task.inputs, inputs);
            assert_eq!(task.outputs, vec!["memo".to_owned()]);
            admit_repo_session(&f, &run, task, &payload, &producer, &recipient).await?;
        } else if matches!(profile, "historical" | "legacy_worktree_history") {
            sqlx::query("INSERT INTO review_source_release_admissions(admission_id,run_id,recipient_json,policy_version,sources_json,admitted_at) VALUES($1,$2,$3,0,'[]','2026-12-09T00:00:00Z')")
                .bind(uuid::Uuid::new_v4().to_string()).bind(f.run.to_string()).bind(serde_json::to_string(&recipient)?).execute(&f.pool).await?;
        } else {
            access::admit_provider_release(&f.pool, &recipient, &[]).await?;
            if profile == "legacy_worktree_current" {
                let initial: String = sqlx::query_scalar("SELECT facts->>'sources_json' FROM public.publication_guards WHERE store_id=current_setting('chainworks.store_id') AND relation='control_review_source_release_admissions' AND facts->>'run_id'=$1 AND forge.field(facts->>'recipient_json','$.agent_execution_id')=$2 ORDER BY (facts->>'admission_order')::bigint DESC LIMIT 1")
                    .bind(f.run.to_string()).bind(&producer).fetch_one(&f.pool).await?;
                assert!(
                    matches!(serde_json::from_str::<Vec<SourceProvenance>>(&initial)?.as_slice(), [SourceProvenance::IdeaSeed{run_id,..}] if *run_id == f.run)
                );
            }
        }
        let body = json!({"summary":quote}).to_string();
        let digest = db::evidence_spool::sha256_hex(body.as_bytes());
        let outputs = BTreeMap::from([("memo".to_string(), body.clone())]);
        let generation = workflow_outputs::commit(
            &f.pool,
            &CommitOutputs {
                run_id: f.run,
                stage_execution_id: &f.stage,
                agent_execution_id: Some(&producer),
                expected_generation: base,
                idempotency_key: "memo",
                inputs: &inputs,
                outputs: &outputs,
            },
        )
        .await
        .map_err(|e| e.context(format!("mission memo in {profile}")))?;
        let artifact = domain::ids::ArtifactId::new().to_string();
        let file = uuid::Uuid::new_v4().to_string();
        let raw = f.root.path().join("memo.json");
        std::fs::write(&raw, &body)?;
        sqlx::query("INSERT INTO artifacts(id,run_id,stage_id,agent_id,name,contract_id,format,file_path,checksum_sha256,size_bytes,provider,created_at) VALUES($1,$2,'review',$3,'memo','memo_v1','json',$4,$5,$6,'codex_acp','2026-12-09T00:00:00Z')").bind(&artifact).bind(f.run.to_string()).bind(role).bind(raw.to_str().unwrap()).bind(&digest).bind(body.len() as i64).execute(&f.pool).await?;
        sqlx::query("INSERT INTO artifact_contract_generations(generation_id,run_id,artifact_id,contract_id,canonical_path,raw_path,raw_status,canonical_status,source_stage_execution_id,source_agent_execution_id,source_generation_verified,valid,created_at) VALUES($1,$2,$3,'memo_v1',$4,$5,'valid','valid',$6,$7,1,1,'2026-12-09T00:00:00Z')").bind(&file).bind(f.run.to_string()).bind(&artifact).bind(f.root.path().join("canonical.json").to_str().unwrap()).bind(raw.to_str().unwrap()).bind(&f.stage).bind(&producer).execute(&f.pool).await?;
        if worktree {
            // Recover from the bound original delivery after mutable run metadata drifts.
            sqlx::query("UPDATE runs SET worktree_root=NULL,target_branch=NULL WHERE id=$1")
                .bind(f.run.to_string())
                .execute(&f.pool)
                .await?;
        }
        let admin = Principal::new("admin", PrincipalClass::Operator);
        let rules:Vec<_>=["idea","input.idea"].iter().map(|name|json!({"recipient":{"kind":"principal","run_id":f.run,"principal_id":name},"source_name":name,"allowed":false})).collect();
        super::payload(
            f.call(
                &admin,
                "review_source_access.configure.v1",
                json!({"run_id":f.run,"expected_version":0,"rules":rules}),
            )
            .await,
        );
        sqlx::query("UPDATE ideas SET body='changed' WHERE id=$1")
            .bind(run.idea_id.to_string())
            .execute(&f.pool)
            .await?;
        let selector = json!({"type":"json_pointer","pointer":"/summary"});
        let record = f.args("memo", generation, &body, selector.clone());
        let file_args = json!({"run_id":f.run,"source":{"type":"file_generation","name":"memo","generation_id":file,"source_sha256":digest},"selector":selector});
        for name in ["admin", "idea", "input.idea"] {
            let reader = Principal::new(name, PrincipalClass::Operator);
            let visible = name == "admin" || profile == "legacy" || later_tree;
            for args in [&record, &file_args] {
                let read = f
                    .call(&reader, "review_evidence.read.v1", args.clone())
                    .await;
                assert_eq!(
                    read.error.is_none(),
                    visible,
                    "{profile}/{name} {args} {:?}",
                    read.error
                );
                if visible {
                    assert_eq!(
                        STANDARD
                            .decode(super::payload(read)["fragment_base64"].as_str().unwrap())?,
                        serde_json::to_vec(&quote)?
                    );
                } else {
                    assert_eq!(code(read), "not_found");
                }
            }
            let resource = super::idea_seed::resource(
                &f,
                &reader,
                &format!(
                    "chainworks://runs/{}/workflow-outputs/{generation}/memo",
                    f.run
                ),
            )
            .await;
            assert_eq!(
                resource.result.is_some(),
                visible,
                "resource {profile}/{name}"
            );
        }
        if later_tree {
            // The original output, accepted generation, reader policy and claimed
            // session stay fixed as the next implementation stage provisions Git.
            let implementation = &plan.states["state_7_implementation_started"];
            assert!(implementation
                .tasks
                .iter()
                .any(|t| t.agent.worktree_write_enabled
                    && t.agent.worktree_strategy.as_deref() == Some("dedicated")));
            sqlx::query("UPDATE agent_executions SET status='completed' WHERE id=$1")
                .bind(&producer)
                .execute(&f.pool)
                .await?;
            sqlx::query("UPDATE stage_executions SET status='completed' WHERE id=$1")
                .bind(&f.stage)
                .execute(&f.pool)
                .await?;
            sqlx::query("UPDATE runs SET current_state=$1 WHERE id=$2")
                .bind(&implementation.id)
                .bind(f.run.to_string())
                .execute(&f.pool)
                .await?;
            provision_worktree(&f, &run, &idea.title).await?;
            for reader in ["idea", "input.idea"] {
                let reader = Principal::new(reader, PrincipalClass::Operator);
                for args in [&record, &file_args] {
                    let response = f
                        .call(&reader, "review_evidence.read.v1", args.clone())
                        .await;
                    assert!(
                        response.error.is_none(),
                        "later provisioning hid an independent accepted output: {:?}",
                        response.error
                    );
                    assert_eq!(
                        STANDARD.decode(
                            super::payload(response)["fragment_base64"]
                                .as_str()
                                .unwrap()
                        )?,
                        serde_json::to_vec(&quote)?
                    );
                }
            }
            // An unbound or replaced claim cannot attest to the original cwd.
            sqlx::query("UPDATE artifact_source_generation_claims SET current_session_generation_id=NULL WHERE agent_execution_id=$1")
                .bind(&producer).execute(&f.pool).await?;
            let denied = Principal::new("idea", PrincipalClass::Operator);
            assert_eq!(
                code(
                    f.call(&denied, "review_evidence.read.v1", record.clone())
                        .await
                ),
                "not_found"
            );
        }
        if matches!(profile, "legacy" | "legacy_worktree_history") {
            if profile == "legacy" {
                // Older flat stores can lose both the original claim and the frozen
                // role. Unknown delivery cannot justify a protected seed exemption.
                sqlx::query("UPDATE runs SET workflow_snapshot_json=NULL,workflow_snapshot_hash=NULL,catalog_snapshot_json=NULL,catalog_snapshot_hash=NULL WHERE id=$1")
                    .bind(f.run.to_string()).execute(&f.pool).await?;
            }
            sqlx::query(
                "DELETE FROM artifact_source_generation_claims WHERE source_work_item_id=$1",
            )
            .bind(&producer)
            .execute(&f.pool)
            .await?;
            let denied = Principal::new("idea", PrincipalClass::Operator);
            assert_eq!(
                code(
                    f.call(&denied, "review_evidence.read.v1", record.clone())
                        .await
                ),
                "not_found"
            );
        }
        if matches!(profile, "current" | "legacy_worktree_current") {
            access::admit_provider_continuation(&f.pool, &recipient).await?;

            let stored:String=sqlx::query_scalar("SELECT facts->>'sources_json' FROM public.publication_guards WHERE store_id=current_setting('chainworks.store_id') AND relation='control_review_source_release_admissions' AND facts->>'run_id'=$1 AND forge.field(facts->>'recipient_json','$.agent_execution_id')=$2 ORDER BY (facts->>'admission_order')::bigint DESC LIMIT 1").bind(f.run.to_string()).bind(&producer).fetch_one(&f.pool).await?;
            assert!(serde_json::from_str::<Vec<SourceProvenance>>(&stored)?
                .iter()
                .any(|s| matches!(s, SourceProvenance::IdeaSeed { .. })));
            sqlx::query("UPDATE runs SET catalog_snapshot_hash=$1 WHERE id=$2")
                .bind("0".repeat(64))
                .bind(f.run.to_string())
                .execute(&f.pool)
                .await?;
            assert!(f
                .call(&admin, "review_evidence.read.v1", record)
                .await
                .error
                .is_some());
        }
    }
    Ok(())
}
