use anyhow::Result;
use db::repos::review_source_access::{self as access, AccessError, PolicyRule, Recipient};
use domain::{
    ids::{AgentExecutionId, IdeaId, RunId, StageExecutionId},
    review_context::SourceReference,
};
use sqlx::PgPool;

async fn seed(pool: &PgPool) -> Result<(RunId, String, Vec<String>)> {
    let run = RunId::new();
    let idea = IdeaId::new().to_string();
    let stage = StageExecutionId::new().to_string();
    sqlx::query("INSERT INTO ideas(id,title,body,created_at) VALUES($1,'p113','test','now')")
        .bind(&idea)
        .execute(pool)
        .await?;
    sqlx::query("INSERT INTO runs(id,idea_id,workflow_id,workflow_title,workspace_root,artifact_root,started_at) VALUES($1,$2,'p113','P113','unused','unused','now')").bind(run.to_string()).bind(idea).execute(pool).await?;
    sqlx::query("INSERT INTO stage_executions(id,run_id,stage_id,label,started_at) VALUES($1,$2,'refine','refine','now')").bind(&stage).bind(run.to_string()).execute(pool).await?;
    let mut agents = vec![];
    for _ in 0..2 {
        let id = AgentExecutionId::new().to_string();
        sqlx::query("INSERT INTO agent_executions(id,stage_execution_id,owner_id,agent_id,provider,started_at) VALUES($1,$2,$2,'author','fixture','now')").bind(&id).bind(&stage).execute(pool).await?;
        agents.push(id);
    }
    Ok((run, stage, agents))
}

async fn publish_source(
    pool: &PgPool,
    run: RunId,
    stage: &str,
    name: &str,
) -> Result<SourceReference> {
    let body = "evidence";
    let outputs = std::collections::BTreeMap::from([(name.to_owned(), body.to_owned())]);
    let generation = db::repos::workflow_outputs::commit(
        pool,
        &db::repos::workflow_outputs::CommitOutputs {
            run_id: run,
            stage_execution_id: stage,
            agent_execution_id: None,
            expected_generation: 0,
            idempotency_key: name,
            inputs: &[],
            outputs: &outputs,
        },
    )
    .await?;
    Ok(SourceReference {
        run_id: run,
        name: name.into(),
        producing_generation: generation,
        source_sha256: db::evidence_spool::sha256_hex(body.as_bytes()),
    })
}

#[tokio::test]
async fn p113_same_run_recipients_revocation_cache_provenance_and_policy_cas() -> Result<()> {
    let pool = crate::pg_fixture::registered("").await?;
    let (run, stage, agents) = seed(&pool).await?;
    let recipient = |index: usize| Recipient::Agent {
        run_id: run,
        stage_execution_id: stage.clone(),
        role_id: "author".into(),
        agent_execution_id: agents[index].clone(),
    };
    let a = recipient(0);
    let b = recipient(1);
    let source = publish_source(&pool, run, &stage, "restricted_review").await?;
    let sources = vec![source.clone()];
    let rules = vec![PolicyRule {
        recipient: b.clone(),
        source_name: source.name.clone(),
        allowed: false,
    }];
    assert_eq!(access::configure(&pool, run, 0, &rules).await?, 1);
    // Identical response-loss retry does not advance the policy version.
    assert_eq!(access::configure(&pool, run, 0, &rules).await?, 1);
    let cache = access::authorize(&pool, &a, &sources).await?;
    let normative: serde_json::Value = serde_json::from_str(include_str!(
        "../../../../docs/evidence/rollout-contract/review-context/failure-cases.fixture.json"
    ))?;
    let denied_case = normative["cases"]
        .as_array()
        .unwrap()
        .iter()
        .find(|case| case["case_id"] == "required-source-denied-after-cache")
        .unwrap();
    assert_eq!(denied_case["input"]["excerpt_already_cached"], true);
    assert!(matches!(
        access::authorize(&pool, &b, &sources)
            .await
            .unwrap_err()
            .downcast_ref(),
        Some(AccessError::NotFound)
    ));
    access::admit_release(&pool, &a, &sources, Some(&cache)).await?;
    let revoked = vec![PolicyRule {
        recipient: a.clone(),
        source_name: source.name.clone(),
        allowed: false,
    }];
    access::configure(&pool, run, 1, &revoked).await?;
    assert!(matches!(
        access::admit_release(&pool, &a, &sources, Some(&cache))
            .await
            .unwrap_err()
            .downcast_ref(),
        Some(AccessError::NotFound)
    ));
    // Retry/resume observes the durable revocation, with or without a cache.
    assert!(access::admit_release(&pool, &a, &sources, None)
        .await
        .is_err());
    let admissions_after_revocation: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM review_source_release_admissions WHERE run_id=$1")
            .bind(run.to_string())
            .fetch_one(&pool)
            .await?;
    assert_eq!(
        admissions_after_revocation, 1,
        "{}: denied cached bytes have zero new release admissions",
        denied_case["case_id"]
    );
    access::configure(&pool, run, 2, &[]).await?;
    assert!(matches!(
        access::admit_release(&pool, &a, &sources, Some(&cache))
            .await
            .unwrap_err()
            .downcast_ref(),
        Some(AccessError::StaleAuthorization)
    ));
    let fresh = access::authorize(&pool, &a, &sources).await?;
    let mut changed = sources.clone();
    changed[0].source_sha256 = "b".repeat(64);
    assert!(matches!(
        access::admit_release(&pool, &a, &changed, Some(&fresh))
            .await
            .unwrap_err()
            .downcast_ref(),
        Some(AccessError::IntegrityMismatch)
    ));
    assert!(access::admit_release(&pool, &b, &sources, Some(&fresh))
        .await
        .is_err());
    access::admit_release(&pool, &a, &sources, Some(&fresh)).await?;
    let count: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM review_source_release_admissions WHERE run_id=$1")
            .bind(run.to_string())
            .fetch_one(&pool)
            .await?;
    assert_eq!(count, 2, "only admitted releases have audit rows");
    assert!(access::configure(&pool, run, 1, &[]).await.is_err());
    let mut foreign = source;
    foreign.run_id = RunId::new();
    assert!(access::authorize(&pool, &a, &[foreign]).await.is_err());
    let mut wrong_role = a;
    if let Recipient::Agent { role_id, .. } = &mut wrong_role {
        *role_id = "another-role".into();
    }
    assert!(access::authorize(&pool, &wrong_role, &sources)
        .await
        .is_err());
    Ok(())
}

#[tokio::test]
async fn p113_source_revocation_survives_database_reopen() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let url = format!(
        "{}",
        directory.path().join("review.db").display()
    );
    let pool = crate::pg_fixture::registered(&url).await?;
    let (run, stage, _) = seed(&pool).await?;
    let recipient = Recipient::Principal {
        run_id: run,
        principal_id: "reader".into(),
    };
    let source = publish_source(&pool, run, &stage, "private").await?;
    let cached = access::authorize(&pool, &recipient, std::slice::from_ref(&source)).await?;
    access::configure(
        &pool,
        run,
        0,
        &[PolicyRule {
            recipient: recipient.clone(),
            source_name: source.name.clone(),
            allowed: false,
        }],
    )
    .await?;
    pool.close().await;
    let reopened = crate::pg_fixture::registered(&url).await?;
    for cached in [Some(&cached), None] {
        assert!(matches!(
            access::admit_release(&reopened, &recipient, std::slice::from_ref(&source), cached)
                .await
                .unwrap_err()
                .downcast_ref(),
            Some(AccessError::NotFound)
        ));
    }
    Ok(())
}

async fn claimed_output(
    pool: &PgPool,
    run: RunId,
    stage: &str,
    agent: &str,
    task: &str,
    inputs: &[&str],
    name: &str,
    body: &str,
    generation: i64,
) -> Result<SourceReference> {
    let payload = serde_json::json!({"task_name":task,"agent_id":"author","stage_execution_id":stage,
        "task_inputs":inputs,"task_outputs":[name],"workflow_output_generation":generation,
        "workflow_output_execution":agent,"workflow_data_plane":"forge_api_v1","run_id":run,"stage_id":"refine",
        "p058_claimed":{"agent_execution_id":agent,"artifact_claim_key":{
            "run_id":run,"stage_execution_id":stage,"owner_kind":"stage_execution",
            "owner_id":stage,"agent_execution_id":agent,"source_work_item_id":agent
        }}});
    sqlx::query("INSERT INTO work_items(id,kind,payload_json,status,run_id,stage_id,attempt_count,created_at,scheduled_at) VALUES($1,'invoke_agent',$2,'running',$3,'refine',1,'now','now')")
        .bind(agent).bind(payload.to_string()).bind(run.to_string()).execute(pool).await?;
    sqlx::query("INSERT INTO artifact_source_generation_claims(run_id,owner_id,stage_execution_id,agent_execution_id,source_work_item_id,created_at,updated_at) VALUES($1,$2,$2,$3,$3,'now','now')")
        .bind(run.to_string()).bind(stage).bind(agent).execute(pool).await?;
    let outputs = std::collections::BTreeMap::from([(name.to_owned(), body.to_owned())]);
    // The request does not declare any optional/inline kind. The server derives
    // those exclusively from the validated claimed task above.
    let version = db::repos::workflow_outputs::commit(
        pool,
        &db::repos::workflow_outputs::CommitOutputs {
            run_id: run,
            stage_execution_id: stage,
            agent_execution_id: Some(agent),
            expected_generation: generation,
            idempotency_key: agent,
            inputs: &[],
            outputs: &outputs,
        },
    )
    .await?;
    Ok(SourceReference {
        run_id: run,
        name: name.into(),
        producing_generation: version,
        source_sha256: db::evidence_spool::sha256_hex(body.as_bytes()),
    })
}

#[tokio::test]
async fn p113_claimed_lineage_proves_inline_and_first_review_absence_without_hiding_required_loss(
) -> Result<()> {
    let pool = crate::pg_fixture::registered("").await?;
    let (run, stage, agents) = seed(&pool).await?;
    sqlx::query("UPDATE runs SET status='running',current_state='refine' WHERE id=$1")
        .bind(run.to_string())
        .execute(&pool)
        .await?;
    sqlx::query("UPDATE stage_executions SET status='running' WHERE id=$1")
        .bind(&stage)
        .execute(&pool)
        .await?;
    let proposal = claimed_output(
        &pool,
        run,
        &stage,
        &agents[0],
        "create_proposal",
        &["input.idea"],
        "proposal_current",
        "proposal from the inline idea",
        0,
    )
    .await?;
    let review = claimed_output(
        &pool,
        run,
        &stage,
        &agents[1],
        "dynamic_review_security",
        &[
            "proposal_current",
            "proposal_feedback_coverage",
            "reviewer_scope_plan",
            "score_lift_backlog",
        ],
        "selected_reviewer",
        "review copies the proposal",
        1,
    )
    .await?;
    let recipient = Recipient::Principal {
        run_id: run,
        principal_id: "reader".into(),
    };
    let cached = access::authorize(&pool, &recipient, std::slice::from_ref(&review)).await?;
    access::admit_release(
        &pool,
        &recipient,
        std::slice::from_ref(&review),
        Some(&cached),
    )
    .await?;
    let kinds:Vec<(String,String)>=sqlx::query_as("SELECT name,kind FROM workflow_output_input_provenance WHERE run_id=$1 ORDER BY generation,name").bind(run.to_string()).fetch_all(&pool).await?;
    assert!(kinds.contains(&("input.idea".into(), "inline_idea".into())));
    assert_eq!(
        kinds
            .iter()
            .filter(|(_, kind)| kind == "absent_first_review")
            .count(),
        3
    );
    assert!(sqlx::query("UPDATE workflow_output_input_provenance SET kind='absent_first_review' WHERE run_id=$1 AND name='proposal_current'").bind(run.to_string()).execute(&pool).await.is_err());
    // Both genuine output and inline seed restrictions remain source-specific.
    for (version, name) in [(0, "proposal_current"), (1, "input.idea")] {
        access::configure(
            &pool,
            run,
            version,
            &[PolicyRule {
                recipient: recipient.clone(),
                source_name: name.into(),
                allowed: false,
            }],
        )
        .await?;
        assert!(access::admit_release(
            &pool,
            &recipient,
            std::slice::from_ref(&review),
            Some(&cached)
        )
        .await
        .is_err());
    }
    access::configure(&pool, run, 2, &[]).await?;
    // Projection loss cannot retroactively relabel a real original optional.
    sqlx::query("DELETE FROM workflow_output_versions WHERE run_id=$1 AND generation=$2 AND name=$3")
        .bind(run.to_string())
        .bind(proposal.producing_generation)
        .bind(&proposal.name)
        .execute(&pool)
        .await?;
    for _ in 0..2 {
        assert!(matches!(
            access::authorize(&pool, &recipient, std::slice::from_ref(&review))
                .await
                .unwrap_err()
                .downcast_ref(),
            Some(AccessError::NotFound)
        ));
    }
    Ok(())
}

#[tokio::test]
async fn p113_unproven_missing_input_is_never_inline_or_optional() -> Result<()> {
    let pool = crate::pg_fixture::registered("").await?;
    let (run, stage, agents) = seed(&pool).await?;
    let inputs = vec![
        "input.idea".into(),
        "score_lift_backlog".into(),
        "missing_original".into(),
    ];
    let outputs =
        std::collections::BTreeMap::from([("derived".to_owned(), "copied data".to_owned())]);
    let generation = db::repos::workflow_outputs::commit(
        &pool,
        &db::repos::workflow_outputs::CommitOutputs {
            run_id: run,
            stage_execution_id: &stage,
            agent_execution_id: None,
            expected_generation: 0,
            idempotency_key: "no-claimed-task",
            inputs: &inputs,
            outputs: &outputs,
        },
    )
    .await?;
    let source = SourceReference {
        run_id: run,
        name: "derived".into(),
        producing_generation: generation,
        source_sha256: db::evidence_spool::sha256_hex(b"copied data"),
    };
    let recipient = Recipient::Principal {
        run_id: run,
        principal_id: "reader".into(),
    };
    assert!(matches!(
        access::authorize(&pool, &recipient, &[source])
            .await
            .unwrap_err()
            .downcast_ref(),
        Some(AccessError::NotFound)
    ));
    let kinds: Vec<String> =
        sqlx::query_scalar("SELECT kind FROM workflow_output_input_provenance WHERE run_id=$1")
            .bind(run.to_string())
            .fetch_all(&pool)
            .await?;
    assert!(kinds.iter().all(|kind| kind == "missing_required"));
    sqlx::query("UPDATE runs SET status='running',current_state='refine' WHERE id=$1")
        .bind(run.to_string())
        .execute(&pool)
        .await?;
    sqlx::query("UPDATE stage_executions SET status='running',iteration=2 WHERE id=$1")
        .bind(&stage)
        .execute(&pool)
        .await?;
    let later = claimed_output(
        &pool,
        run,
        &stage,
        &agents[0],
        "dynamic_review_security",
        &["score_lift_backlog"],
        "later_reviewer",
        "incomplete later review",
        1,
    )
    .await?;
    assert!(matches!(
        access::authorize(&pool, &recipient, &[later])
            .await
            .unwrap_err()
            .downcast_ref(),
        Some(AccessError::NotFound)
    ));
    let kind:String=sqlx::query_scalar("SELECT kind FROM workflow_output_input_provenance WHERE run_id=$1 AND generation=2 AND name='score_lift_backlog'").bind(run.to_string()).fetch_one(&pool).await?;
    assert_eq!(
        kind, "missing_required",
        "later review absence must never get the first-review exemption"
    );
    Ok(())
}

#[tokio::test]
async fn p113_prompt_only_accepted_assignment_sources_remain_provenance_after_clean_proposal_replacement(
) -> Result<()> {
    use domain::review_context::{
        CriterionAssignment, DecisionIssuer, EvidenceReference, EvidenceSelector, ReviewCriterion,
        ReviewItemRevision, ReviewerScopePlan, SourceIssueReference,
    };
    let pool = crate::pg_fixture::registered("").await?;
    let (run, stage, agents) = seed(&pool).await?;
    sqlx::query("UPDATE runs SET status='running',current_state='refine' WHERE id=$1")
        .bind(run.to_string())
        .execute(&pool)
        .await?;
    sqlx::query("UPDATE stage_executions SET status='running' WHERE id=$1")
        .bind(&stage)
        .execute(&pool)
        .await?;
    let original = publish_source(&pool, run, &stage, "old_review_source").await?;
    let old_proposal = publish_source(&pool, run, &stage, "proposal_current").await?;
    let scope = ReviewerScopePlan {
        run_id: run,
        source_review_pass_id: "old-pass".into(),
        review_pass_id: "next-pass".into(),
        reviewed_proposal: old_proposal,
        items: vec![ReviewItemRevision {
            run_id: run,
            source_review_pass_id: "old-pass".into(),
            item_id: "old-item".into(),
            item_revision: 1,
            previous_item_revision: None,
            obligation: None,
            criteria: vec![ReviewCriterion {
                criterion_id: "old-criterion".into(),
                required: true,
                sources: vec![EvidenceReference {
                    source: original.clone(),
                    selector: EvidenceSelector::Bytes { start: 0, end: 8 },
                }],
                source_issue_ids: vec![SourceIssueReference {
                    source: original.clone(),
                    issue_id: "old-issue".into(),
                }],
            }],
        }],
        assignments: vec![CriterionAssignment {
            item_id: "old-item".into(),
            item_revision: 1,
            criterion_id: "old-criterion".into(),
            owners: vec![DecisionIssuer::Reviewer {
                agent_execution_id: agents[1].clone(),
            }],
        }],
    };
    let mut tx = pool.begin().await?;
    db::repos::review_context::accept_scope_plan_tx(&mut tx, &scope).await?;
    tx.commit().await?;
    let clean_outputs = std::collections::BTreeMap::from([(
        "proposal_current".to_owned(),
        "independent clean replacement".to_owned(),
    )]);
    let generation = db::repos::workflow_outputs::commit(
        &pool,
        &db::repos::workflow_outputs::CommitOutputs {
            run_id: run,
            stage_execution_id: &stage,
            agent_execution_id: None,
            expected_generation: 2,
            idempotency_key: "manual-clean-proposal",
            inputs: &[],
            outputs: &clean_outputs,
        },
    )
    .await?;
    let clean = SourceReference {
        run_id: run,
        name: "proposal_current".into(),
        producing_generation: generation,
        source_sha256: db::evidence_spool::sha256_hex(b"independent clean replacement"),
    };
    let actor = |index: usize| Recipient::Agent {
        run_id: run,
        stage_execution_id: stage.clone(),
        role_id: "author".into(),
        agent_execution_id: agents[index].clone(),
    };
    // A principal ID resembling an execution ID is not a trusted producer
    // binding, and another execution's release must not taint clean outputs.
    access::admit_release(
        &pool,
        &Recipient::Principal {
            run_id: run,
            principal_id: agents[0].clone(),
        },
        std::slice::from_ref(&original),
        None,
    )
    .await?;
    access::admit_release(&pool, &actor(0), std::slice::from_ref(&clean), None).await?;
    let unrelated = claimed_output(
        &pool,
        run,
        &stage,
        &agents[0],
        "independent_review",
        &["proposal_current"],
        "unrelated_reviewer",
        "clean independent result",
        3,
    )
    .await?;
    // Production's typed assignment preflight passes these retained criteria
    // into the same server-owned admission writer; they are prompt-only, not
    // task_inputs and not references declared by the provider's output body.
    access::admit_release(&pool, &actor(1), &[clean.clone(), original.clone()], None).await?;
    let reviewer = claimed_output(
        &pool,
        run,
        &stage,
        &agents[1],
        "dynamic_review_security",
        &["proposal_current"],
        "new_reviewer",
        "copied retained criterion evidence",
        4,
    )
    .await?;
    let declared: Vec<String> = serde_json::from_str(
        &sqlx::query_scalar::<_, String>(
            "SELECT inputs_json FROM workflow_output_generations WHERE run_id=$1 AND generation=$2",
        )
        .bind(run.to_string())
        .bind(reviewer.producing_generation)
        .fetch_one(&pool)
        .await?,
    )?;
    assert_eq!(declared, vec!["proposal_current"]);
    let inputs = vec!["new_reviewer".to_owned()];
    let outputs = std::collections::BTreeMap::from([(
        "proposal_review_summary".to_owned(),
        "copied retained criterion evidence".to_owned(),
    )]);
    let summary_generation = db::repos::workflow_outputs::commit(
        &pool,
        &db::repos::workflow_outputs::CommitOutputs {
            run_id: run,
            stage_execution_id: &stage,
            agent_execution_id: None,
            expected_generation: 5,
            idempotency_key: "derived-summary",
            inputs: &inputs,
            outputs: &outputs,
        },
    )
    .await?;
    let summary = SourceReference {
        run_id: run,
        name: "proposal_review_summary".into(),
        producing_generation: summary_generation,
        source_sha256: db::evidence_spool::sha256_hex(b"copied retained criterion evidence"),
    };
    let reader = Recipient::Principal {
        run_id: run,
        principal_id: "restricted-reader".into(),
    };
    let cached = access::authorize(&pool, &reader, std::slice::from_ref(&summary)).await?;
    access::configure(
        &pool,
        run,
        0,
        &[PolicyRule {
            recipient: reader.clone(),
            source_name: original.name.clone(),
            allowed: false,
        }],
    )
    .await?;
    for source in [&reviewer, &summary] {
        assert!(
            matches!(
                access::authorize(&pool, &reader, std::slice::from_ref(source))
                    .await
                    .unwrap_err()
                    .downcast_ref(),
                Some(AccessError::NotFound)
            ),
            "prompt-only source lost for {}",
            source.name
        );
    }
    assert!(access::admit_release(
        &pool,
        &reader,
        std::slice::from_ref(&summary),
        Some(&cached)
    )
    .await
    .is_err());
    access::authorize(&pool, &reader, &[unrelated]).await?;
    Ok(())
}

#[tokio::test]
async fn p113_system_delivery_receipt_keeps_exact_snapshot_sources_without_tainting_other_outputs(
) -> Result<()> {
    let pool = crate::pg_fixture::registered("").await?;
    let (run, stage, _) = seed(&pool).await?;
    let old = publish_source(&pool, run, &stage, "same_source").await?;
    let replacement =
        std::collections::BTreeMap::from([("same_source".into(), "new evidence".into())]);
    let new_generation = db::repos::workflow_outputs::commit(
        &pool,
        &db::repos::workflow_outputs::CommitOutputs {
            run_id: run,
            stage_execution_id: &stage,
            agent_execution_id: None,
            expected_generation: 1,
            idempotency_key: "new-same-source",
            inputs: &[],
            outputs: &replacement,
        },
    )
    .await?;
    let new = SourceReference {
        run_id: run,
        name: "same_source".into(),
        producing_generation: new_generation,
        source_sha256: db::evidence_spool::sha256_hex(b"new evidence"),
    };
    let separate = publish_source(&pool, run, &stage, "separate_secret").await?;
    let sources = vec![old.clone(), new.clone(), separate.clone()];
    let receipt_body = "native receipt with the exact canonical review snapshot";
    let outputs =
        std::collections::BTreeMap::from([("delivery_receipt".into(), receipt_body.into())]);
    let mut tx = pool.begin().await?;
    let generation = db::repos::workflow_outputs::commit_tx(
        &mut tx,
        &db::repos::workflow_outputs::CommitOutputs {
            run_id: run,
            stage_execution_id: &stage,
            agent_execution_id: None,
            expected_generation: 3,
            idempotency_key: "native-system-receipt",
            inputs: &[],
            outputs: &outputs,
        },
    )
    .await?;
    // Fixture is the immutable supplemental metadata emitted in the same
    // acceptance transaction; its content is never inferred from receipt JSON.
    let digest = db::evidence_spool::sha256_hex(&serde_json::to_vec(&sources)?);
    let receipt_hash = db::evidence_spool::sha256_hex(receipt_body.as_bytes());
    sqlx::query("INSERT INTO workflow_output_input_provenance(run_id,generation,name,kind,basis_json) VALUES($1,$2,$3,'missing_required',$4)")
        .bind(run.to_string()).bind(generation).bind("@p113_system_delivery_receipt")
        .bind(serde_json::json!({"purpose":"system_delivery_receipt_v1","receipt_sha256":receipt_hash,"source_count":sources.len(),"sources_sha256":digest}).to_string())
        .execute(&mut *tx).await?;
    for (index, source) in sources.iter().enumerate() {
        sqlx::query("INSERT INTO workflow_output_input_provenance(run_id,generation,name,kind,source_generation,source_sha256,basis_json) VALUES($1,$2,$3,'workflow_output',$4,$5,$6)")
            .bind(run.to_string()).bind(generation).bind(format!("@p113_system_delivery_receipt/{index:04}"))
            .bind(source.producing_generation).bind(&source.source_sha256)
            .bind(serde_json::json!({"purpose":"system_delivery_source_v1","receipt_sha256":receipt_hash,"source_name":source.name}).to_string())
            .execute(&mut *tx).await?;
    }
    access::record_system_delivery_sources_tx(&mut tx, run, generation, &sources).await?;
    assert!(
        access::record_system_delivery_sources_tx(&mut tx, run, generation, &sources[..2])
            .await
            .is_err()
    );
    tx.commit().await?;
    let receipt = SourceReference {
        run_id: run,
        name: "delivery_receipt".into(),
        producing_generation: generation,
        source_sha256: receipt_hash,
    };
    let reader = Recipient::Principal {
        run_id: run,
        principal_id: "receipt-reader".into(),
    };
    let allowed = access::authorize(&pool, &reader, std::slice::from_ref(&receipt)).await?;
    for source in &sources {
        assert!(
            allowed.sources.contains(&source.clone().into()),
            "exact snapshot source missing: {source:?}"
        );
    }
    access::configure(
        &pool,
        run,
        0,
        &[PolicyRule {
            recipient: reader.clone(),
            source_name: separate.name.clone(),
            allowed: false,
        }],
    )
    .await?;
    assert!(matches!(
        access::authorize(&pool, &reader, std::slice::from_ref(&receipt))
            .await
            .unwrap_err()
            .downcast_ref(),
        Some(AccessError::NotFound)
    ));
    let ordinary = publish_source(&pool, run, &stage, "ordinary_output").await?;
    // Even purpose-shaped supplemental rows do not turn an ordinary system
    // generation into a delivery-receipt authority.
    sqlx::query("INSERT INTO workflow_output_input_provenance(run_id,generation,name,kind,basis_json) VALUES($1,$2,$3,'missing_required',$4)")
        .bind(run.to_string()).bind(ordinary.producing_generation).bind("@p113_system_delivery_receipt")
        .bind(serde_json::json!({"purpose":"system_delivery_receipt_v1","receipt_sha256":ordinary.source_sha256,"source_count":999,"sources_sha256":"x"}).to_string())
        .execute(&pool).await?;
    access::authorize(&pool, &reader, &[ordinary]).await?;
    Ok(())
}

#[tokio::test]
async fn p113_system_delivery_binding_is_atomic_exact_and_fails_closed() -> Result<()> {
    let pool = crate::pg_fixture::registered("").await?;
    let (run, stage, _) = seed(&pool).await?;
    let source = publish_source(&pool, run, &stage, "private_source").await?;
    let outputs = std::collections::BTreeMap::from([(
        "delivery_receipt".into(),
        "empty initial native receipt".into(),
    )]);
    let mut tx = pool.begin().await?;
    let generation = db::repos::workflow_outputs::commit_tx(
        &mut tx,
        &db::repos::workflow_outputs::CommitOutputs {
            run_id: run,
            stage_execution_id: &stage,
            agent_execution_id: None,
            expected_generation: 1,
            idempotency_key: "system-exact-binding",
            inputs: &[],
            outputs: &outputs,
        },
    )
    .await?;
    let mut foreign = source.clone();
    foreign.run_id = RunId::new();
    assert!(
        access::record_system_delivery_sources_tx(&mut tx, run, generation, &[foreign])
            .await
            .is_err()
    );
    let mut changed = source.clone();
    changed.source_sha256 = "f".repeat(64);
    assert!(access::record_system_delivery_sources_tx(
        &mut tx,
        run,
        generation,
        &[changed.clone()]
    )
    .await
    .is_err());
    assert!(access::record_system_delivery_sources_tx(
        &mut tx,
        run,
        generation,
        &[source.clone(), changed]
    )
    .await
    .is_err());
    let mut future = source.clone();
    future.producing_generation = generation;
    assert!(
        access::record_system_delivery_sources_tx(&mut tx, run, generation, &[future])
            .await
            .is_err()
    );
    let count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM workflow_output_input_provenance WHERE run_id=$1 AND generation=$2",
    )
    .bind(run.to_string())
    .bind(generation)
    .fetch_one(&mut *tx)
    .await?;
    assert_eq!(
        count, 0,
        "invalid bindings must not leave a partial manifest"
    );
    access::record_system_delivery_sources_tx(
        &mut tx,
        run,
        generation,
        std::slice::from_ref(&source),
    )
    .await?;
    access::record_system_delivery_sources_tx(
        &mut tx,
        run,
        generation,
        std::slice::from_ref(&source),
    )
    .await?;
    assert!(
        access::record_system_delivery_sources_tx(&mut tx, run, generation, &[])
            .await
            .is_err()
    );
    // A deliberately rejected statement aborts PostgreSQL's entire current
    // transaction level. Retain the successful binding, not its attempted edit.
    sqlx::query("SAVEPOINT rejected_edit").execute(&mut *tx).await?;
    assert!(sqlx::query("UPDATE workflow_output_input_provenance SET basis_json='{}' WHERE run_id=$1 AND generation=$2")
        .bind(run.to_string()).bind(generation).execute(&mut *tx).await.is_err());
    sqlx::query("ROLLBACK TO rejected_edit").execute(&mut *tx).await?;
    sqlx::query("RELEASE rejected_edit").execute(&mut *tx).await?;
    tx.commit().await?;
    let reader = Recipient::Principal {
        run_id: run,
        principal_id: "restricted-receipt-reader".into(),
    };
    access::configure(
        &pool,
        run,
        0,
        &[PolicyRule {
            recipient: reader.clone(),
            source_name: source.name.clone(),
            allowed: false,
        }],
    )
    .await?;
    let ordinary = publish_source(&pool, run, &stage, "other_system_output").await?;
    let mut tx = pool.begin().await?;
    assert!(access::record_system_delivery_sources_tx(
        &mut tx,
        run,
        ordinary.producing_generation,
        std::slice::from_ref(&source)
    )
    .await
    .is_err());
    tx.rollback().await?;
    // An empty snapshot still has a durable manifest, so it remains readable
    // without borrowing access to an unrelated restricted source.
    let empty_outputs = std::collections::BTreeMap::from([(
        "delivery_receipt".into(),
        "native receipt without review sources".into(),
    )]);
    let mut tx = pool.begin().await?;
    let empty_generation = db::repos::workflow_outputs::commit_tx(
        &mut tx,
        &db::repos::workflow_outputs::CommitOutputs {
            run_id: run,
            stage_execution_id: &stage,
            agent_execution_id: None,
            expected_generation: 3,
            idempotency_key: "system-empty-binding",
            inputs: &[],
            outputs: &empty_outputs,
        },
    )
    .await?;
    access::record_system_delivery_sources_tx(&mut tx, run, empty_generation, &[]).await?;
    tx.commit().await?;
    let empty = SourceReference {
        run_id: run,
        name: "delivery_receipt".into(),
        producing_generation: empty_generation,
        source_sha256: db::evidence_spool::sha256_hex(b"native receipt without review sources"),
    };
    access::authorize(&pool, &reader, &[empty]).await?;
    let missing_outputs =
        std::collections::BTreeMap::from([("delivery_receipt".into(), "unbound receipt".into())]);
    let unbound = db::repos::workflow_outputs::commit(
        &pool,
        &db::repos::workflow_outputs::CommitOutputs {
            run_id: run,
            stage_execution_id: &stage,
            agent_execution_id: None,
            expected_generation: 4,
            idempotency_key: "system-unbound",
            inputs: &[],
            outputs: &missing_outputs,
        },
    )
    .await?;
    let unbound = SourceReference {
        run_id: run,
        name: "delivery_receipt".into(),
        producing_generation: unbound,
        source_sha256: db::evidence_spool::sha256_hex(b"unbound receipt"),
    };
    assert!(matches!(
        access::authorize(&pool, &reader, std::slice::from_ref(&unbound))
            .await
            .unwrap_err()
            .downcast_ref(),
        Some(AccessError::NotFound)
    ));
    sqlx::query("INSERT INTO workflow_output_input_provenance(run_id,generation,name,kind,basis_json) VALUES($1,$2,$3,'missing_required',$4)")
        .bind(run.to_string()).bind(unbound.producing_generation).bind("@p113_system_delivery_receipt")
        .bind(serde_json::json!({"purpose":"system_delivery_receipt_v1","receipt_sha256":"0".repeat(64),"source_count":0,"sources_sha256":db::evidence_spool::sha256_hex(b"[]")}).to_string())
        .execute(&pool).await?;
    assert!(matches!(
        access::authorize(&pool, &reader, &[unbound])
            .await
            .unwrap_err()
            .downcast_ref(),
        Some(AccessError::NotFound)
    ));
    Ok(())
}

#[tokio::test]
async fn p113_native_receipt_rechecks_over_a_thousand_accepted_sources() -> Result<()> {
    use db::repos::workflow_outputs::{commit, commit_tx, CommitOutputs};
    use std::collections::BTreeMap;
    let pool = crate::pg_fixture::registered("").await?;
    let (run, stage, _) = seed(&pool).await?;
    let values: BTreeMap<_, _> = (0..1025)
        .map(|i| (format!("source-{i}"), "body".to_owned()))
        .collect();
    let shared = CommitOutputs {
        run_id: run,
        stage_execution_id: &stage,
        agent_execution_id: None,
        expected_generation: 0,
        idempotency_key: "history",
        inputs: &[],
        outputs: &values,
    };
    let epoch = commit(&pool, &shared).await?;
    let sources: Vec<_> = values
        .keys()
        .map(|name| SourceReference {
            run_id: run,
            name: name.clone(),
            producing_generation: epoch,
            source_sha256: db::evidence_spool::sha256_hex(b"body"),
        })
        .collect();
    let mut tx = pool.begin().await?;
    let receipt = BTreeMap::from([("delivery_receipt".into(), "frozen".into())]);
    let generation = commit_tx(
        &mut tx,
        &CommitOutputs {
            expected_generation: epoch,
            outputs: &receipt,
            idempotency_key: "receipt",
            ..shared
        },
    )
    .await?;
    access::record_system_delivery_sources_tx(&mut tx, run, generation, &sources).await?;
    tx.commit().await?;
    let pointer = SourceReference {
        run_id: run,
        name: "delivery_receipt".into(),
        producing_generation: generation,
        source_sha256: db::evidence_spool::sha256_hex(b"frozen"),
    };
    let reader = Recipient::Principal {
        run_id: run,
        principal_id: "reader".into(),
    };
    assert_eq!(
        access::authorize(&pool, &reader, std::slice::from_ref(&pointer))
            .await?
            .sources
            .len(),
        1027 // the receipt, its 1,025 immutable outputs, and the canonical Idea seed
    );
    access::configure(
        &pool,
        run,
        0,
        &[PolicyRule {
            recipient: reader.clone(),
            source_name: sources.last().unwrap().name.clone(),
            allowed: false,
        }],
    )
    .await?;
    assert!(matches!(
        access::authorize(&pool, &reader, &[pointer])
            .await
            .unwrap_err()
            .downcast_ref(),
        Some(AccessError::NotFound)
    ));
    Ok(())
}

#[path = "review_source_access/idea_paging.rs"]
mod idea_paging;

#[cfg(test)]
mod pg_fixture {
    include!(concat!(env!("CARGO_MANIFEST_DIR"), "/../db/src/test_postgres.rs"));
}
