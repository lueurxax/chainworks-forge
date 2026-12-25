use super::*;
use db::repos::{review_context, workflow_outputs};
use domain::{ids::StageExecutionId, review_context::*};
use serde_json::{json, Value};

async fn fixture(
    transport: &str,
) -> Result<(
    PgPool,
    tempfile::TempDir,
    domain::run::Run,
    String,
    DeliveryConfiguration,
)> {
    fixture_db(transport, false).await
}

async fn fixture_db(
    transport: &str,
    persisted: bool,
) -> Result<(
    PgPool,
    tempfile::TempDir,
    domain::run::Run,
    String,
    DeliveryConfiguration,
)> {
    let dir = tempfile::tempdir()?;
    let url = if persisted {
        format!("{}", dir.path().join("control.db").display())
    } else {
        "".into()
    };
    let pool = crate::pg_fixture::registered(&url).await?;
    let definition = format!(
        r#"schema_version: 1
workflow:
  id: receipt_parity
  name: Receipt parity
  review_context_contract_version: v1
  execution:
    artifact_transport: {transport}
initial_state: release
states:
  release:
    label: Release
    type: end
    owner: system_delivery
"#
    );
    let workflow_path = dir.path().join("workflow.yaml");
    let catalog_path = dir.path().join("agents.yaml");
    std::fs::write(&workflow_path, definition)?;
    std::fs::write(
        &catalog_path,
        r#"backend_profiles:
  native:
    provider: claude_acp
permission_profiles:
  ORCH: {}
contracts:
  LeadResolutionContract:
    format: json
    required_fields: [resolution_mode, requires_operator_confirmation, recommended_action, rationale_summary]
artifacts:
  delivery_receipt: frozen-delivery/delivery-receipt.json
agents:
  - id: system_delivery
    system_role: lead
    backend_profile: native
    permission_profile: ORCH
    lead_resolution_contract: LeadResolutionContract
"#,
    )?;
    let plan = workflow::compiler::compile(
        workflow_path.to_str().unwrap(),
        catalog_path.to_str().unwrap(),
    )?;
    let run_id = RunId::new();
    let stage = StageExecutionId::new().to_string();
    let idea = domain::ids::IdeaId::new();
    sqlx::query("INSERT INTO ideas(id,title,body,status,created_at) VALUES($1,'Receipt parity','Review source','active',$2)")
        .bind(idea.to_string()).bind(chrono::Utc::now().to_rfc3339()).execute(&pool).await?;
    let run: domain::run::Run = serde_json::from_value(json!({
        "id":run_id,"idea_id":idea,"status":"running","workflow_id":"receipt-parity","workflow_title":"Receipt parity",
        "workspace_root":dir.path(),"artifact_root":dir.path().join("artifacts"),"worktree_root":dir.path(),"started_at":chrono::Utc::now(),
        "workflow_yaml_path":workflow_path,"agent_catalog_yaml_path":catalog_path,
        "workflow_snapshot_json":plan.workflow_snapshot_json,"catalog_snapshot_json":plan.catalog_snapshot_json,
        "workflow_snapshot_hash":plan.workflow_snapshot_hash,"catalog_snapshot_hash":plan.catalog_snapshot_hash,
    }))?;
    runs::insert(&pool, &run).await?;
    sqlx::query("INSERT INTO stage_executions(id,run_id,stage_id,label,status,started_at) VALUES($1,$2,'release','Release','running',$3)")
        .bind(&stage).bind(run_id.to_string()).bind(chrono::Utc::now().to_rfc3339()).execute(&pool).await?;
    let outputs = BTreeMap::from([
        ("proposal_current".into(), "Accepted proposal".into()),
        (
            "original_review".into(),
            json!({"issues":[{"issue_id":"A","finding":"Original criterion"}]}).to_string(),
        ),
    ]);
    let generation = workflow_outputs::commit(
        &pool,
        &workflow_outputs::CommitOutputs {
            run_id,
            stage_execution_id: &stage,
            agent_execution_id: None,
            expected_generation: 0,
            idempotency_key: "receipt-originals",
            inputs: &[],
            outputs: &outputs,
        },
    )
    .await?;
    let source = |name: &str| SourceReference {
        run_id,
        name: name.into(),
        producing_generation: generation,
        source_sha256: db::evidence_spool::sha256_hex(outputs[name].as_bytes()),
    };
    let mut tx = db::writer::begin_repository_transaction(&pool, "workflow_outputs.commit").await?;
    review_context::accept_scope_plan_tx(
        &mut tx,
        &ReviewerScopePlan {
            run_id,
            source_review_pass_id: "original-pass".into(),
            review_pass_id: "assigned-pass".into(),
            reviewed_proposal: source("proposal_current"),
            items: vec![ReviewItemRevision {
                run_id,
                source_review_pass_id: "original-pass".into(),
                item_id: "A".into(),
                item_revision: 1,
                previous_item_revision: None,
                obligation: None,
                criteria: vec![ReviewCriterion {
                    criterion_id: "A".into(),
                    required: true,
                    sources: vec![EvidenceReference {
                        source: source("original_review"),
                        selector: EvidenceSelector::JsonPointer {
                            pointer: "/issues/0".into(),
                        },
                    }],
                    source_issue_ids: vec![],
                }],
            }],
            assignments: vec![],
        },
    )
    .await?;
    review_context::record_author_answers_tx(&mut tx, run_id, "original-pass", &["A".into()])
        .await?;
    tx.commit().await?;
    let packet = json!({"review_pass_id":"original-pass","accepted_review_generation":generation,
        "selection_manifest_generation":generation,"selection_manifest_sha256":source("original_review").source_sha256,
        "writer_input_manifest_sha256":db::evidence_spool::sha256_hex(&serde_json::to_vec(&vec![source("proposal_current"),source("original_review")])?),
        "writer_input_manifest":{"inputs":[source("proposal_current"),source("original_review")]},
        "review_package_status":"complete","review_package_reason_code":null,"frozen_mode_preserved":true});
    stages::update_validation_failure_json(&pool, stage.parse()?, &packet.to_string()).await?;
    let started = Instant::now();
    crate::review_context_handoff::observe_package_phase(
        &pool,
        run_id,
        &stage,
        "assembly",
        started.elapsed().as_millis() as u64,
        None,
    )
    .await?;
    let config = DeliveryConfiguration {
        repo_identifier: "receipt-parity".into(),
        repo_root: dir.path().display().to_string(),
        base_branch: "main".into(),
        worktree_base_path: dir.path().display().to_string(),
        target_branch: "review".into(),
        release_target_id: None,
        release_mode: None,
    };
    Ok((pool, dir, run, stage, config))
}

#[tokio::test]
async fn review_context_native_receipt_builder_freezes_shared_readback() -> Result<()> {
    let (pool, _dir, run, _stage, config) = fixture("files").await?;
    let events = crate::event_bus::new_bus(8);
    let queue = WorkQueue::new(pool.clone());
    let orchestrator = Arc::new(Orchestrator::new(
        pool.clone(),
        events.clone(),
        queue.clone(),
    ));
    let executor = BackgroundExecutor::new(
        pool.clone(),
        queue,
        orchestrator,
        Arc::new(AcpRuntimeManager::new_with_adapters(vec![])),
        events,
    );
    let before = review_context::readback_json(&pool, run.id).await?;
    let release = ReleaseResult {
        git_manifest: None,
        git_receipt: None,
        bundle_manifest: None,
        upload_receipt: None,
        succeeded: true,
        failure_stage: None,
        failure_reason: None,
    };
    let receipt = executor
        .build_release_delivery_receipt(&run, &config, &release, "Receipt parity", None)
        .await?
        .unwrap();
    let receipt: Value = serde_json::to_value(&receipt)?;
    assert_eq!(
        receipt["review_context"], before,
        "native release receipt must use the shared persisted snapshot"
    );
    assert_eq!(before["passes"][0]["answered_item_count"], 1);
    assert_eq!(before["passes"][0]["verified_item_count"], 0);
    assert_eq!(before["passes"][0]["reopened_item_count"], 0);
    assert_eq!(before["delivery"]["review_package_status"], "complete");
    assert!(before["delivery"]["review_package_duration_ms"].is_number());
    Ok(())
}

#[tokio::test]
async fn review_context_native_file_receipt_preserves_snapshot_and_original_source_authorization(
) -> Result<()> {
    use db::repos::review_source_access::{self, PolicyRule, Recipient, SourceProvenance};
    use std::os::unix::fs::PermissionsExt;
    let (pool, _dir, run, stage, config) = fixture("files").await?;
    let events = crate::event_bus::new_bus(8);
    let queue = WorkQueue::new(pool.clone());
    let orchestrator = Arc::new(Orchestrator::new(
        pool.clone(),
        events.clone(),
        queue.clone(),
    ));
    let executor = BackgroundExecutor::new(
        pool.clone(),
        queue,
        orchestrator,
        Arc::new(AcpRuntimeManager::new_with_adapters(vec![])),
        events,
    );
    let before = review_context::readback_json(&pool, run.id).await?;
    let release = ReleaseResult {
        git_manifest: None,
        git_receipt: None,
        bundle_manifest: None,
        upload_receipt: None,
        succeeded: true,
        failure_stage: None,
        failure_reason: None,
    };
    let first = executor
        .prepare_delivery_receipt_artifact_if_absent(
            &run,
            &config,
            &release,
            "Receipt parity",
            None,
            "release",
            "native",
            None,
        )
        .await?
        .context("native receipt was not prepared")?;
    let accepted = workflow_outputs::read_artifact_uri(&pool, run.id, &first.file_path).await?;
    assert!(accepted.agent_execution_id.is_none());
    assert_eq!(accepted.stage_execution_id, stage);
    let receipt: Value = serde_json::from_str(&accepted.content)?;
    assert_eq!(receipt["review_context"], before);
    assert_eq!(
        first.checksum_sha256.as_deref(),
        Some(accepted.sha256.as_str())
    );
    let canonical = executor.resolve_release_artifact_path(&run, "delivery_receipt");
    assert_eq!(std::fs::read(&canonical)?, accepted.content.as_bytes());
    assert_eq!(
        std::fs::metadata(&canonical)?.permissions().mode() & 0o777,
        0o600
    );
    // The accepted snapshot survives an interrupted artifact-index write and
    // subsequent live package changes without rebuilding or replacing bytes.
    crate::review_context_handoff::observe_package_phase(
        &pool,
        run.id,
        &stage,
        "revalidation",
        0,
        Some("selection_manifest_mismatch"),
    )
    .await?;
    assert_ne!(review_context::readback_json(&pool, run.id).await?, before);
    let replay = executor
        .prepare_delivery_receipt_artifact_if_absent(
            &run,
            &config,
            &release,
            "Receipt parity",
            None,
            "release",
            "native",
            None,
        )
        .await?
        .unwrap();
    assert_eq!(replay.file_path, first.file_path);
    assert_eq!(replay.checksum_sha256, first.checksum_sha256);
    assert_eq!(std::fs::read(&canonical)?, accepted.content.as_bytes());
    let persisted = executor
        .persist_delivery_receipt_if_absent(
            &run,
            &config,
            &release,
            "Receipt parity",
            None,
            "release",
            "native",
            None,
        )
        .await?
        .unwrap();
    assert_eq!(persisted, first.file_path);
    // A crash after the winning transaction may leave an indexed receipt
    // without its projection. Repair uses only the accepted immutable bytes.
    std::fs::remove_file(&canonical)?;
    super::review_context_receipt::replay_file_projection(&pool, &run, &accepted).await?;
    assert_eq!(std::fs::read(&canonical)?, accepted.content.as_bytes());
    std::fs::remove_file(&canonical)?;
    let duplicate = executor
        .persist_delivery_receipt_if_absent(
            &run,
            &config,
            &release,
            "Receipt parity",
            None,
            "release",
            "native",
            None,
        )
        .await?;
    assert!(duplicate.is_none());
    assert_eq!(std::fs::read(&canonical)?, accepted.content.as_bytes());
    assert_eq!(
        workflow_outputs::current_generation(&pool, run.id).await?,
        accepted.generation
    );
    let reference =
        review_source_access::workflow_reference_for_uri(&pool, run.id, &persisted).await?;
    let recipient = Recipient::Principal {
        run_id: run.id,
        principal_id: "receipt-reader".into(),
    };
    let authorization =
        review_source_access::authorize(&pool, &recipient, &[reference.clone()]).await?;
    assert!(authorization.sources.iter().any(
        |source| matches!(source,SourceProvenance::WorkflowOutput {source}
        if source.name=="original_review" && source.producing_generation==1)
    ));
    // A newer same-name review cannot replace the original exact dependency.
    let newer = BTreeMap::from([(
        "original_review".into(),
        "New unrelated reviewer output".into(),
    )]);
    workflow_outputs::commit(
        &pool,
        &workflow_outputs::CommitOutputs {
            run_id: run.id,
            stage_execution_id: &stage,
            agent_execution_id: None,
            expected_generation: accepted.generation,
            idempotency_key: "later-review",
            inputs: &[],
            outputs: &newer,
        },
    )
    .await?;
    let still_original =
        review_source_access::authorize(&pool, &recipient, &[reference.clone()]).await?;
    assert_eq!(still_original.sources, authorization.sources);
    review_source_access::configure(
        &pool,
        run.id,
        0,
        &[PolicyRule {
            recipient: recipient.clone(),
            source_name: "original_review".into(),
            allowed: false,
        }],
    )
    .await?;
    let denied = review_source_access::authorize(&pool, &recipient, &[reference.clone()])
        .await
        .unwrap_err();
    let missing = SourceReference {
        run_id: run.id,
        name: "missing-receipt".into(),
        producing_generation: accepted.generation,
        source_sha256: accepted.sha256,
    };
    let unavailable = review_source_access::authorize(&pool, &recipient, &[missing])
        .await
        .unwrap_err();
    assert_eq!(denied.to_string(), unavailable.to_string());
    assert!(review_source_access::admit_release(
        &pool,
        &recipient,
        &[reference],
        Some(&authorization)
    )
    .await
    .is_err());
    Ok(())
}

#[tokio::test]
async fn review_context_native_receipt_projection_uses_frozen_catalog_path_on_prepare_and_replay(
) -> Result<()> {
    let (pool, dir, run, _stage, config) = fixture("files").await?;
    let events = crate::event_bus::new_bus(8);
    let queue = WorkQueue::new(pool.clone());
    let orchestrator = Arc::new(Orchestrator::new(
        pool.clone(),
        events.clone(),
        queue.clone(),
    ));
    let executor = BackgroundExecutor::new(
        pool.clone(),
        queue,
        orchestrator,
        Arc::new(AcpRuntimeManager::new_with_adapters(vec![])),
        events,
    );
    let catalog = run.agent_catalog_yaml_path.as_deref().unwrap();
    let frozen = std::fs::read_to_string(catalog)?;
    std::fs::write(catalog, frozen.replace("frozen-delivery", "live-delivery"))?;
    let old = dir.path().join("frozen-delivery/delivery-receipt.json");
    let new = dir.path().join("live-delivery/delivery-receipt.json");
    assert_eq!(
        executor.resolve_release_artifact_path(&run, "delivery_receipt"),
        new.display().to_string(),
        "the compatibility resolver should still observe the live catalog"
    );
    let release = ReleaseResult {
        git_manifest: None,
        git_receipt: None,
        bundle_manifest: None,
        upload_receipt: None,
        succeeded: true,
        failure_stage: None,
        failure_reason: None,
    };
    let first = executor
        .prepare_delivery_receipt_artifact_if_absent(
            &run,
            &config,
            &release,
            "Receipt parity",
            None,
            "release",
            "native",
            None,
        )
        .await?
        .unwrap();
    let accepted = workflow_outputs::read_artifact_uri(&pool, run.id, &first.file_path).await?;
    assert!(
        old.exists(),
        "native receipt must use its frozen projection path"
    );
    assert_eq!(std::fs::read(&old)?, accepted.content.as_bytes());
    assert!(!new.exists());
    std::fs::remove_file(&old)?;
    std::fs::write(
        catalog,
        frozen.replace("frozen-delivery", "later-live-delivery"),
    )?;
    let replay = executor
        .prepare_delivery_receipt_artifact_if_absent(
            &run,
            &config,
            &release,
            "Receipt parity",
            None,
            "release",
            "native",
            None,
        )
        .await?
        .unwrap();
    assert_eq!(replay.file_path, first.file_path);
    assert_eq!(replay.checksum_sha256, first.checksum_sha256);
    assert_eq!(std::fs::read(&old)?, accepted.content.as_bytes());
    assert!(!dir
        .path()
        .join("later-live-delivery/delivery-receipt.json")
        .exists());
    let mut invalid = run.clone();
    invalid.catalog_snapshot_hash = Some("0".repeat(64));
    assert!(executor
        .prepare_review_context_delivery_artifact(
            &invalid,
            &config,
            &release,
            "Receipt parity",
            None,
            "release"
        )
        .await
        .is_err());
    assert_eq!(std::fs::read(&old)?, accepted.content.as_bytes());
    assert_eq!(
        workflow_outputs::current_generation(&pool, run.id).await?,
        accepted.generation
    );
    Ok(())
}

#[tokio::test]
async fn review_context_native_receipt_partial_projection_failure_replays_accepted_bytes(
) -> Result<()> {
    use std::io::Write;
    let (pool, _dir, run, _stage, config) = fixture("files").await?;
    let events = crate::event_bus::new_bus(8);
    let queue = WorkQueue::new(pool.clone());
    let orchestrator = Arc::new(Orchestrator::new(
        pool.clone(),
        events.clone(),
        queue.clone(),
    ));
    let executor = BackgroundExecutor::new(
        pool.clone(),
        queue,
        orchestrator,
        Arc::new(AcpRuntimeManager::new_with_adapters(vec![])),
        events,
    );
    let release = ReleaseResult {
        git_manifest: None,
        git_receipt: None,
        bundle_manifest: None,
        upload_receipt: None,
        succeeded: true,
        failure_stage: None,
        failure_reason: None,
    };
    let first = executor
        .prepare_delivery_receipt_artifact_if_absent(
            &run,
            &config,
            &release,
            "Receipt parity",
            None,
            "release",
            "native",
            None,
        )
        .await?
        .unwrap();
    let accepted = workflow_outputs::read_artifact_uri(&pool, run.id, &first.file_path).await?;
    let path = executor.resolve_release_artifact_path(&run, "delivery_receipt");
    std::fs::remove_file(&path)?;
    let failure = super::review_context_receipt::write_projection_with(
        &path,
        &accepted.content,
        |file, bytes| {
            file.write_all(&bytes[..bytes.len() / 2])?;
            Err(std::io::Error::other("injected receipt write interruption"))
        },
    );
    assert!(failure.is_err());
    assert!(
        !Path::new(&path).exists(),
        "interrupted receipt write must not expose a partial final projection"
    );
    let replay = executor
        .prepare_delivery_receipt_artifact_if_absent(
            &run,
            &config,
            &release,
            "Receipt parity",
            None,
            "release",
            "native",
            None,
        )
        .await?
        .unwrap();
    assert_eq!(replay.file_path, first.file_path);
    assert_eq!(replay.checksum_sha256, first.checksum_sha256);
    assert_eq!(std::fs::read(&path)?, accepted.content.as_bytes());
    std::fs::write(&path, b"foreign incomplete receipt")?;
    assert!(executor
        .prepare_delivery_receipt_artifact_if_absent(
            &run,
            &config,
            &release,
            "Receipt parity",
            None,
            "release",
            "native",
            None
        )
        .await
        .is_err());
    assert_eq!(std::fs::read(&path)?, b"foreign incomplete receipt");
    assert_eq!(
        workflow_outputs::current_generation(&pool, run.id).await?,
        accepted.generation
    );
    Ok(())
}

#[tokio::test]
async fn review_context_large_and_accumulated_decisions_freeze_complete_native_receipts(
) -> Result<()> {
    for (transport, count, basis_bytes) in [
        ("files", 5usize, 220 * 1024usize),
        ("versioned_api", 40, 28 * 1024),
    ] {
        let (pool, dir, run, stage, config) = fixture_db(transport, true).await?;
        let mut plan = review_context::readback(&pool, run.id)
            .await?
            .passes
            .remove(0)
            .scope_plan;
        plan.review_pass_id = "selected-review".into();
        sqlx::query("UPDATE runs SET current_state='release' WHERE id=$1")
            .bind(run.id.to_string())
            .execute(&pool)
            .await?;
        let mut owners = Vec::new();
        for n in 0..5 {
            let id = uuid::Uuid::new_v4().to_string();
            sqlx::query("INSERT INTO agent_executions(id,stage_execution_id,owner_id,agent_id,provider,status,started_at) VALUES ($1,$2,$3,$4,'fixture','running','now')")
                .bind(&id).bind(&stage).bind(&stage).bind(format!("reviewer{n}")).execute(&pool).await?;
            let payload = json!({"task_name":format!("reviewer{n}"),"agent_id":format!("reviewer{n}"),
                "stage_execution_id":stage,"task_inputs":[],"task_outputs":[format!("reviewer_{n}")],
                "workflow_output_generation":0,"workflow_output_execution":id,
                "workflow_data_plane":"forge_api_v1","run_id":run.id,"stage_id":"release",
                "p058_claimed":{"agent_execution_id":id,"artifact_claim_key":{
                    "run_id":run.id,"stage_execution_id":stage,"owner_kind":"stage_execution",
                    "owner_id":stage,"agent_execution_id":id,"source_work_item_id":id
                }}});
            sqlx::query("INSERT INTO work_items(id,kind,payload_json,status,run_id,stage_id,attempt_count,created_at,scheduled_at) VALUES($1,'invoke_agent',$2,'running',$3,'release',1,'now','now')")
                .bind(&id).bind(payload.to_string()).bind(run.id.to_string()).execute(&pool).await?;
            sqlx::query("INSERT INTO artifact_source_generation_claims(run_id,owner_id,stage_execution_id,agent_execution_id,source_work_item_id,created_at,updated_at) VALUES($1,$2,$2,$3,$3,'now','now')")
                .bind(run.id.to_string()).bind(&stage).bind(&id).execute(&pool).await?;
            owners.push(DecisionIssuer::Reviewer {
                agent_execution_id: id,
            });
        }
        plan.assignments = vec![CriterionAssignment {
            item_id: "A".into(),
            item_revision: 1,
            criterion_id: "A".into(),
            owners: owners.clone(),
        }];
        let mut tx = pool.begin().await?;
        review_context::accept_scope_plan_tx(&mut tx, &plan).await?;
        tx.commit().await?;
        for n in 0..count {
            let issuer = owners[n % owners.len()].clone();
            let DecisionIssuer::Reviewer {
                ref agent_execution_id,
            } = issuer
            else {
                unreachable!()
            };
            let decision = ReviewItemDecisionV1 {
                schema_version: 1,
                run_id: run.id,
                source_review_pass_id: plan.source_review_pass_id.clone(),
                review_pass_id: plan.review_pass_id.clone(),
                item_id: "A".into(),
                item_revision: 1,
                reviewed_proposal: plan.reviewed_proposal.clone(),
                issuer: issuer.clone(),
                decision_id: format!("d{n}"),
                expected_previous_decision_id: n.checked_sub(5).map(|p| format!("d{p}")),
                criterion_results: vec![CriterionResult {
                    criterion_id: "A".into(),
                    status: CriterionStatus::Verified,
                    basis: "x".repeat(basis_bytes),
                    evidence: plan.items[0].criteria[0].sources.clone(),
                }],
            };
            let name = format!("reviewer_{}", n % 5);
            let body = json!({"review_item_decisions":[decision]}).to_string();
            let outputs = BTreeMap::from([(name.clone(), body.clone())]);
            // Match normal publication. The routing decision must see the
            // committed claim, then acceptance and its receipt share a writer.
            sqlx::query("UPDATE work_items SET payload_json=(payload_json::jsonb||jsonb_build_object('workflow_output_generation',$1::bigint))::text WHERE id=$2")
                .bind(n as i64+1).bind(agent_execution_id).execute(&pool).await?;
            let request = workflow_outputs::CommitOutputs {
                run_id: run.id,
                stage_execution_id: &stage,
                agent_execution_id: Some(agent_execution_id),
                expected_generation: n as i64 + 1,
                idempotency_key: &format!("decision-{n}"),
                inputs: &[],
                outputs: &outputs,
            };
            let prepared = workflow_outputs::prepare(&pool, &request).await?;
            let mut tx =
                db::writer::begin_repository_transaction(&pool, "workflow_outputs.commit").await?;
            let generation = workflow_outputs::commit_prepared_tx(&mut tx, &prepared).await?;
            let source = SourceReference {
                run_id: run.id,
                name,
                producing_generation: generation,
                source_sha256: db::evidence_spool::sha256_hex(body.as_bytes()),
            };
            review_context::accept_decision_tx(&mut tx, &decision, &source).await?;
            tx.commit().await?;
        }
        let expected = review_context::readback_json(&pool, run.id).await?;
        let typed = review_context::readback(&pool, run.id).await?;
        assert_eq!(expected["passes"], serde_json::to_value(typed.passes)?);
        assert_eq!(expected["passes"][0]["verified_item_count"], 1);
        assert_eq!(
            expected["passes"][0]["decisions"].as_array().unwrap().len(),
            count
        );
        let events = crate::event_bus::new_bus(8);
        let queue = WorkQueue::new(pool.clone());
        let executor = BackgroundExecutor::new(
            pool.clone(),
            queue.clone(),
            Arc::new(Orchestrator::new(pool.clone(), events.clone(), queue)),
            Arc::new(AcpRuntimeManager::new_with_adapters(vec![])),
            events,
        );
        let release = ReleaseResult {
            git_manifest: None,
            git_receipt: None,
            bundle_manifest: None,
            upload_receipt: None,
            succeeded: true,
            failure_stage: None,
            failure_reason: None,
        };
        let receipt = executor
            .build_release_delivery_receipt(&run, &config, &release, "large history", None)
            .await?
            .unwrap();
        let manifest = receipt.review_context.as_ref().unwrap();
        assert_eq!(manifest["representation"], "paged_json_v1");
        assert_eq!(
            manifest["snapshot_sha256"],
            db::evidence_spool::sha256_hex(&serde_json::to_vec(&expected)?)
        );
        assert!(serde_json::to_vec(&receipt)?.len() < 1024 * 1024);
        if transport == "files" {
            let artifact = executor
                .prepare_delivery_receipt_artifact_if_absent(
                    &run,
                    &config,
                    &release,
                    "large history",
                    None,
                    "release",
                    "native",
                    None,
                )
                .await?
                .unwrap();
            let accepted =
                workflow_outputs::read_artifact_uri(&pool, run.id, &artifact.file_path).await?;
            assert_eq!(
                serde_json::from_str::<Value>(&accepted.content)?["review_context"],
                *manifest
            );
        }
        let digest = manifest["snapshot_sha256"].as_str().unwrap();
        drop(executor);
        pool.close().await;
        let reopened = crate::pg_fixture::registered(&format!(
            "{}",
            dir.path().join("control.db").display()
        ))
        .await?;
        let json = serde_json::to_vec(&expected)?;
        let chunks = json.chunks(manifest["page_bytes"].as_u64().unwrap() as usize);
        assert_eq!(
            chunks.len(),
            manifest["page_count"].as_u64().unwrap() as usize
        );
        for (index, chunk) in chunks.enumerate() {
            let part =
                review_context::snapshot::snapshot_page(&reopened, run.id, digest, index as i64)
                    .await?;
            assert_eq!(part["page_sha256"], db::evidence_spool::sha256_hex(chunk));
        }
    }
    Ok(())
}
