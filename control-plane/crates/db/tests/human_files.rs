#[path = "support/human_publication.rs"]
mod publication_fixture;
use anyhow::Result;
use db::repos::workflow_outputs::{self, CommitOutputs};
use domain::ids::{ApprovalId, IdeaId, RunId, StageExecutionId};
use sqlx::PgPool;
use std::{collections::BTreeMap, sync::Arc};

async fn pool(url: &str) -> Result<PgPool> {
    let pool = crate::pg_fixture::registered(url).await?;
    db::repos::human_files::recover_historical_questions(&pool).await?;
    Ok(pool)
}

// Exercise the real snapshot admission step while the fixture keeps its
// exclusive owner lease for repair. A second owner would only test contention.
async fn expect_admission_error(pool: &PgPool, expected: &str) -> Result<()> {
    use db::session_store::{connection, Execution};
    let owner = connection::identity(&mut *pool.acquire().await?).await?.parse()?;
    let objects = connection::objects(pool)?;
    let server = crate::pg_fixture::server().await?;
    crate::pg_fixture::require_owner(pool, server.clone()).await?;
    let rejected = Execution::admit(server.clone(), owner, &objects).await;
    server.close().await;
    let error = rejected.err().expect("invalid snapshot admitted");
    assert!(format!("{error:#}").contains(expected), "{error:#}");
    Ok(())
}

async fn run(pool: &PgPool) -> Result<(RunId, String)> {
    let idea = IdeaId::new().to_string();
    let run = RunId::new();
    let stage = StageExecutionId::new().to_string();
    sqlx::query("INSERT INTO ideas(id,title,body,created_at) VALUES ($1,'test','brief','now')")
        .bind(&idea)
        .execute(pool)
        .await?;
    sqlx::query("INSERT INTO runs(id,idea_id,status,workflow_id,workflow_title,workspace_root,artifact_root,started_at) VALUES ($1,$2,'running','wf','wf','unused','unused','now')").bind(run.to_string()).bind(idea).execute(pool).await?;
    sqlx::query("INSERT INTO stage_executions(id,run_id,stage_id,label,status,started_at) VALUES ($1,$2,'review','review','running','now')").bind(&stage).bind(run.to_string()).execute(pool).await?;
    Ok((run, stage))
}

async fn accept(
    pool: &PgPool,
    run: RunId,
    stage: &str,
    base: i64,
    data: BTreeMap<String, String>,
) -> Result<i64> {
    workflow_outputs::commit(
        pool,
        &CommitOutputs {
            run_id: run,
            stage_execution_id: stage,
            agent_execution_id: None,
            expected_generation: base,
            idempotency_key: &format!("batch-{base}"),
            inputs: &[],
            outputs: &data,
        },
    )
    .await
}

#[tokio::test]
async fn pinned_approval_survives_restart_and_machine_output_growth() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let url = format!(
        "{}",
        tmp.path().join("files.db").display()
    );
    let db = pool(&url).await?;
    let (run, stage) = run(&db).await?;
    use db::repos::{human_files as files, review_source_access::Recipient};
    let reader = Recipient::Principal {
        run_id: run,
        principal_id: "operator".into(),
    };
    let mut base = 0;
    let mut pinned = Vec::new();
    for body in ["first proposal", "second proposal"] {
        base = accept(
            &db,
            run,
            &stage,
            base,
            BTreeMap::from([("proposal_current".to_owned(), body.to_owned())]),
        )
        .await?;
        let id = ApprovalId::new().to_string();
        sqlx::query("INSERT INTO approvals(id,run_id,stage_id,decision,requested_at) VALUES ($1,$2,'gate','requested','2026-12-10T00:00:00Z')").bind(&id).bind(run.to_string()).execute(&db).await?;
        pinned.push(id);
    }
    let mut expected = pinned.clone();
    expected.sort();
    let baseline = publication_cost(&db, run).await?;
    for range in [0..100, 100..1000] {
        let batch = range
            .map(|i| (format!("private-{i}"), "internal".to_owned()))
            .collect();
        base = accept(&db, run, &stage, base, batch).await?;
        assert_eq!(publication_cost(&db, run).await?, baseline);
        let mut ids = files::list(&db, &reader)
            .await?
            .into_iter()
            .map(|m| m.version_id)
            .collect::<Vec<_>>();
        ids.sort();
        assert_eq!(ids, expected);
    }
    db.close().await;
    let db = pool(&url).await?;
    let existing: bool = sqlx::query_scalar(
        "SELECT to_regclass('forge.human_file_publications') IS NOT NULL",
    )
    .fetch_one(&db)
    .await?;
    assert!(
        existing,
        "a pinned human presentation must be registered durably"
    );
    let listed = files::list(&db, &reader).await?;
    assert_eq!(listed.len(), 2);
    for (id, expected) in pinned.iter().zip(["first proposal", "second proposal"]) {
        let file = files::open(&db, &reader, id, true).await?.unwrap();
        assert_eq!(file.content_text.as_deref(), Some(expected));
        assert_eq!(file.metadata.approval_id.as_deref(), Some(id.as_str()));
    }
    Ok(())
}

// Measure the actual production index query separately from per-row source authorization.
async fn publication_cost(pool: &PgPool, run: RunId) -> Result<usize> {
    let mut conn=pool.acquire().await?;
    sqlx::query("ANALYZE public.publication_guards").execute(&mut *conn).await?;
    let plan:serde_json::Value=sqlx::query_scalar(concat!(
        "EXPLAIN (ANALYZE,FORMAT JSON) ",include_str!("../src/repos/human_files/list.sql")))
        .bind(run.to_string()).bind("operator").fetch_one(&mut *conn).await?;
    let root=&plan[0]["Plan"];
    assert_eq!(root["Actual Rows"],2);
    assert!(root.to_string().contains("human_file_publications_page"),"{plan}");
    let count=crate::pg_fixture::plan_visits(root);
    assert!(count>0);
    println!("P117 list rows=2 PostgreSQL visits={count} plan={plan}");
    Ok(count)
}

#[tokio::test]
async fn publication_replay_restrictions_and_streamed_integrity_follow_ownership() -> Result<()> {
    use db::repos::{
        human_files as files,
        review_source_access::{self, PolicyRule, Recipient},
    };
    let db = pool("").await?;
    let (a, _) = run(&db).await?;
    let (b, _) = run(&db).await?;
    let source_a = [publication_fixture::accepted_source(&db, a).await?];
    let source_b = [publication_fixture::accepted_source(&db, b).await?];
    let bytes = vec![42; 150_000];
    let parts = [
        files::PartInput {
            title: "Note",
            mime_type: "text/plain",
            bytes: b"note",
        },
        files::PartInput {
            title: "Audio",
            mime_type: "audio/mpeg",
            bytes: &bytes,
        },
    ];
    let publication = files::Publication {
        run_id: a,
        key: "show-1",
        title: "Review",
        approval_id: None,
        audience_principal: Some("operator"),
        sources: &source_a,
        parts: &parts,
    };
    let mut tx = db.begin().await?;
    let version = files::publish_tx(&mut tx, &publication).await?;
    assert_eq!(files::publish_tx(&mut tx, &publication).await?, version);
    assert!(files::publish_tx(
        &mut tx,
        &files::Publication {
            title: "Changed",
            ..publication
        }
    )
    .await
    .is_err());
    let other = files::publish_tx(
        &mut tx,
        &files::Publication {
            run_id: b,
            sources: &source_b,
            ..publication
        },
    )
    .await?;
    tx.commit().await?;
    let op = Recipient::Principal {
        run_id: a,
        principal_id: "operator".into(),
    };
    let peer = Recipient::Principal {
        run_id: a,
        principal_id: "peer".into(),
    };
    assert!(files::list(&db, &peer).await?.is_empty());
    assert!(files::open(&db, &op, &other, true).await?.is_none());
    assert!(files::component(&db, &op, &other, "1").await?.is_none());
    let doc = files::open(&db, &op, &version, true).await?.unwrap();
    assert!(doc.content_text.is_none());
    assert_eq!(
        doc.components
            .iter()
            .map(|p| p.title.as_str())
            .collect::<Vec<_>>(),
        ["Note", "Audio"]
    );
    let mut stream = files::stream(&db, &op, &version, "1").await?.unwrap();
    assert_eq!(stream.next_chunk().await?.unwrap(), &bytes[..65536]);
    review_source_access::configure(
        &db,
        a,
        0,
        &[PolicyRule {
            recipient: op.clone(),
            source_name: "presentation_source".into(),
            allowed: false,
        }],
    )
    .await?;
    assert!(stream.next_chunk().await.is_err());
    assert!(files::list(&db, &op).await?.is_empty());
    assert!(files::stream(&db, &op, &version, "1").await?.is_none());
    let other_op = Recipient::Principal {
        run_id: b,
        principal_id: "operator".into(),
    };
    let mut permitted = files::stream(&db, &other_op, &other, "1").await?.unwrap();
    let mut copied = vec![];
    while let Some(chunk) = permitted.next_chunk().await? {
        copied.extend(chunk);
    }
    assert_eq!(copied, bytes);
    sqlx::query("UPDATE human_file_chunks SET body=decode(repeat('00',octet_length(body)),'hex') WHERE ordinal=1")
        .execute(&db)
        .await?;
    assert!(files::stream(&db, &other_op, &other, "1").await.is_err());
    assert!(files::stream(&db, &other_op, &other, "0").await?.is_some());
    Ok(())
}

// Only isolated historical comparison exercises the retired migrator.
// Replay its durable queue of candidate links under the PostgreSQL owner.
async fn historical_questions(pool:&PgPool) -> Result<()> {
    sqlx::query("INSERT INTO human_file_historical_questions(run_id,generation,stage,sha256,size_bytes)
        SELECT v.run_id,v.generation,g.stage_execution_id,v.sha256,o.size_bytes
        FROM workflow_output_versions v
        JOIN workflow_output_generations g USING(run_id,generation)
        JOIN workflow_output_objects o USING(sha256)
        WHERE v.name='blocker_boundary_approval_request'")
        .execute(pool).await?;
    Ok(())
}

#[tokio::test]
async fn upgrade_exposes_only_verified_old_pins_without_reading_bodies_in_the_list() -> Result<()> {
    use db::repos::{human_files as files, review_source_access::Recipient};
    let tmp = tempfile::tempdir()?;
    let url = format!(
        "{}",
        tmp.path().join("upgrade.db").display()
    );
    let old = pool(&url).await?;
    let (run, stage) = run(&old).await?;
    let mut ids = vec![];
    let mut generation = 0;
    let long = "proposal line\n".repeat(15_000);
    for text in [None, Some("small"), Some(long.as_str())] {
        if let Some(text) = text {
            generation = accept(
                &old,
                run,
                &stage,
                generation,
                BTreeMap::from([("proposal_current".into(), text.into())]),
            )
            .await?;
        }
        let id = ApprovalId::new().to_string();
        sqlx::query("INSERT INTO approvals(id,run_id,stage_id,decision,requested_at) VALUES ($1,$2,'gate','granted','2026-12-10T00:00:00Z')").bind(&id).bind(run.to_string()).execute(&old).await?;
        ids.push(id);
    }
    old.close().await;
    let db = pool(&url).await?;
    let reader = Recipient::Principal {
        run_id: run,
        principal_id: "operator".into(),
    };
    assert!(files::open(&db, &reader, &ids[0], true).await?.is_none());
    let huge = files::open(&db, &reader, &ids[2], true).await?.unwrap();
    assert!(huge.content_text.is_none());
    let mut stream = files::stream(&db, &reader, &ids[2], "0").await?.unwrap();
    let mut snapshot = vec![];
    while let Some(bytes) = stream.next_chunk().await? {
        snapshot.extend(bytes);
    }
    assert_eq!(snapshot, long.as_bytes());
    let object = db::session_store::connection::objects(&db)?
        .join(huge.metadata.sha256);
    std::fs::remove_file(object)?;
    assert_eq!(files::list(&db, &reader).await?.len(), 2);
    assert_eq!(
        files::open(&db, &reader, &ids[1], true)
            .await?
            .unwrap()
            .content_text
            .as_deref(),
        Some("small")
    );
    assert!(files::stream(&db, &reader, &ids[2], "0").await.is_err());
    Ok(())
}

#[tokio::test]
async fn shared_idea_and_historical_artifact_cannot_be_republished_as_run_local_sources(
) -> Result<()> {
    use db::repos::{
        human_files as files,
        review_source_access::{self, PolicyRule, Recipient, SourceProvenance},
    };
    let db = pool("").await?;
    let (a, _) = run(&db).await?;
    let (protected, _) = run(&db).await?;
    let idea: String = sqlx::query_scalar("SELECT idea_id FROM runs WHERE id=$1")
        .bind(a.to_string())
        .fetch_one(&db)
        .await?;
    sqlx::query("UPDATE runs SET idea_id=$1,workflow_snapshot_json=$2 WHERE id=$3")
        .bind(&idea)
        .bind(r#"{"workflow":{"review_context_contract_version":"v1"}}"#)
        .bind(protected.to_string())
        .execute(&db)
        .await?;
    let artifact = uuid::Uuid::new_v4().to_string();
    sqlx::query("INSERT INTO artifacts(id,run_id,stage_id,agent_id,name,contract_id,format,file_path,provider,created_at,is_pinned) VALUES($1,$2,'old','lead','old-note','note','json','unused','fixture','2026-12-10T00:00:00Z',0)").bind(&artifact).bind(a.to_string()).execute(&db).await?;
    let reader = Recipient::Principal {
        run_id: protected,
        principal_id: "alice".into(),
    };
    review_source_access::configure(
        &db,
        protected,
        0,
        &[PolicyRule {
            recipient: reader,
            source_name: "input.idea".into(),
            allowed: false,
        }],
    )
    .await?;
    assert!(
        review_source_access::ideas::legacy_artifact_idea(&db, a, "alice", |id| id == a)
            .await
            .is_err()
    );
    let sources = [
        SourceProvenance::IdeaSeed {
            run_id: a,
            idea_id: idea.parse()?,
        },
        SourceProvenance::LegacyArtifact {
            run_id: a,
            artifact_id: artifact,
            name: "old-note".into(),
            source_sha256: None,
        },
    ];
    let mut tx = db.begin().await?;
    for (i, source) in sources.iter().enumerate() {
        let attempted = files::publish_tx(
            &mut tx,
            &files::Publication {
                run_id: a,
                key: &format!("raw-{i}"),
                title: "Original material",
                approval_id: None,
                audience_principal: None,
                sources: std::slice::from_ref(source),
                parts: &[files::PartInput {
                    title: "Note",
                    mime_type: "text/plain",
                    bytes: b"historical material",
                }],
            },
        )
        .await;
        assert!(
            attempted.is_err(),
            "raw shared origin has no run-local publication authority: {source:?}"
        );
    }
    tx.commit().await?;
    assert!(files::list(
        &db,
        &Recipient::Principal {
            run_id: a,
            principal_id: "alice".into()
        }
    )
    .await?
    .is_empty());
    Ok(())
}

#[tokio::test]
async fn historical_boundary_decisions_keep_exact_linked_questions_across_restart() -> Result<()> {
    use db::repos::{human_files as files, review_source_access::Recipient};
    const QUESTION: &str = "blocker_boundary_approval_request";
    const GATE: &str = "state_9_blocker_boundary_approval";
    const AT: &str = "2026-12-10T00:00:00Z";
    let tmp = tempfile::tempdir()?;
    let url = format!("{}", tmp.path().join("p094.db").display());
    let old = pool(&url).await?;
    let (run, stage) = run(&old).await?;
    let mut generation = accept(
        &old,
        run,
        &stage,
        0,
        BTreeMap::from([("proposal_current".into(), "prior proposal".into())]),
    )
    .await?;
    // Pre-137 evaluators included the absent previous status as an input on
    // the first pass. Its absence is observable at this exact initial frontier.
    let evaluator = StageExecutionId::new().to_string();
    sqlx::query("INSERT INTO stage_executions(id,run_id,stage_id,label,status,started_at) VALUES($1,$2,'state_9_quality_gate_boundary_evaluated','evaluation','running',$3)")
        .bind(&evaluator).bind(run.to_string()).bind(AT).execute(&old).await?;
    let inputs = ["blocker_boundary_status".to_owned()];
    generation = workflow_outputs::commit(
        &old,
        &CommitOutputs {
            run_id: run,
            stage_execution_id: &evaluator,
            agent_execution_id: None,
            expected_generation: generation,
            idempotency_key: &format!("p094:{evaluator}:evaluate"),
            inputs: &inputs,
            outputs: &BTreeMap::from([(
                "blocker_boundary_status".into(),
                "awaiting decision".into(),
            )]),
        },
    )
    .await?;
    let mut expected = Vec::new();
    for size in [4, 8000] {
        let gate = StageExecutionId::new().to_string();
        sqlx::query("INSERT INTO stage_executions(id,run_id,stage_id,label,status,started_at) VALUES($1,$2,$3,'decision','running',$4)")
            .bind(&gate).bind(run.to_string()).bind(GATE).bind(AT).execute(&old).await?;
        let approval = ApprovalId::new().to_string();
        let body = serde_json::json!({"schema_version":"blocker_boundary_approval_request_v1",
            "approval_link_state":"linked", "approval_id":approval, "run_id":run, "approval_stage_id":GATE,
            "approval_stage_execution_id":gate,"stage_execution_id":gate,"approval_requested_at":AT,
            "question":"?".repeat(size)}).to_string();
        generation = workflow_outputs::commit(
            &old,
            &CommitOutputs {
                run_id: run,
                stage_execution_id: &gate,
                agent_execution_id: None,
                expected_generation: generation,
                idempotency_key: &format!("p094:{gate}:link"),
                inputs: &inputs,
                outputs: &BTreeMap::from([(QUESTION.into(), body.clone())]),
            },
        )
        .await?;
        sqlx::query("INSERT INTO approvals(id,run_id,stage_id,decision,requested_at) VALUES ($1,$2,$3,'granted',$4)")
            .bind(&approval).bind(run.to_string()).bind(GATE).bind(AT).execute(&old).await?;
        expected.push((approval, generation, body));
    }
    let missing = ApprovalId::new().to_string();
    sqlx::query(
        "INSERT INTO approvals(id,run_id,stage_id,decision,requested_at) VALUES($1,$2,$3,'granted',$4)",
    )
    .bind(&missing)
    .bind(run.to_string())
    .bind(GATE)
    .bind(AT)
    .execute(&old)
    .await?;
    historical_questions(&old).await?;
    files::recover_historical_questions(&old).await?;
    old.close().await;
    let reader = Recipient::Principal {
        run_id: run,
        principal_id: "operator".into(),
    };
    for _ in 0..2 {
        let db = pool(&url).await?;
        let listed = files::list(&db, &reader).await?;
        assert_eq!(listed.len(), expected.len());
        assert!(files::open(&db, &reader, &missing, true).await?.is_none());
        for (id, generation, body) in &expected {
            let hash = db::evidence_spool::sha256_hex(body.as_bytes());
            assert!(listed
                .iter()
                .any(|m| &m.version_id == id && m.sha256 == hash));
            let opened = files::open(&db, &reader, id, true).await?.unwrap();
            assert_eq!(opened.content_text.as_deref(), Some(body.as_str()));
            assert_eq!(opened.metadata.sha256, hash);
            let mut tx = db.begin().await?;
            let replayed = files::register_output_tx(
                &mut tx,
                run,
                *generation,
                QUESTION,
                "Blocker boundary approval",
                "application/json",
                &format!("approval:{id}:boundary"),
                Some(id),
            )
            .await?;
            assert_eq!(&replayed, id);
            tx.commit().await?;
        }
        db.close().await;
    }
    // Quarantine prevents all subsequent owner writes. Check it last, after
    // both healthy reopens, and leave the quarantined store for fixture teardown.
    let db = pool(&url).await?;
    sqlx::query(
        "INSERT INTO review_source_quarantine VALUES($1,'unconfined_provider_source_conflict')",
    )
    .bind(run.to_string())
    .execute(&db)
    .await?;
    db.close().await;
    let denied = pool(&url).await.unwrap_err();
    assert!(format!("{denied:#}").contains("source_access_denied"), "{denied:#}");
    Ok(())
}

#[tokio::test]
async fn corrupt_inline_question_never_links_another_decision_on_upgrade_or_restore() -> Result<()>
{
    use db::repos::{human_files as files, review_source_access::Recipient};
    const GATE: &str = "state_9_blocker_boundary_approval";
    const AT: &str = "2026-12-10T00:00:00Z";
    let tmp = tempfile::tempdir()?;
    let url = format!(
        "{}",
        tmp.path().join("restore.db").display()
    );
    let old = pool(&url).await?;
    let (run, stage) = run(&old).await?;
    sqlx::query("UPDATE stage_executions SET stage_id=$1 WHERE id=$2")
        .bind(GATE)
        .bind(&stage)
        .execute(&old)
        .await?;
    let original = ApprovalId::new().to_string();
    let unrelated = ApprovalId::new().to_string();
    for id in [&original, &unrelated] {
        sqlx::query("INSERT INTO approvals(id,run_id,stage_id,decision,requested_at) VALUES($1,$2,$3,'granted',$4)")
            .bind(id).bind(run.to_string()).bind(GATE).bind(AT).execute(&old).await?;
    }
    let question = |approval: &str| {
        serde_json::json!({
        "schema_version": "blocker_boundary_approval_request_v1", "approval_link_state": "linked",
        "approval_id": approval, "run_id": run, "approval_stage_id": GATE,
        "approval_stage_execution_id": stage, "stage_execution_id": stage, "approval_requested_at": AT,
    }).to_string()
    };
    let correct = question(&original);
    let corrupt = question(&unrelated);
    let digest = db::evidence_spool::sha256_hex(correct.as_bytes());
    assert_eq!(correct.len(), corrupt.len());
    assert_ne!(digest, db::evidence_spool::sha256_hex(corrupt.as_bytes()));
    workflow_outputs::commit(
        &old,
        &CommitOutputs {
            run_id: run,
            stage_execution_id: &stage,
            agent_execution_id: None,
            expected_generation: 0,
            idempotency_key: &format!("p094:{stage}:link"),
            inputs: &[],
            outputs: &BTreeMap::from([(
                "blocker_boundary_approval_request".into(),
                correct.clone(),
            )]),
        },
    )
    .await?;
    historical_questions(&old).await?;
    let replace_inline="UPDATE public.workflow_output_objects SET inline_body=encode($1,'hex')
        WHERE store_id=current_setting('chainworks.store_id') AND sha256=$2 AND inline_body IS NOT NULL";
    assert_eq!(
        sqlx::query(replace_inline)
            .bind(corrupt.as_bytes())
            .bind(&digest)
            .execute(&old)
            .await?
            .rows_affected(),
        1
    );
    // Cold restore validates byte integrity before admitting a repository.
    expect_admission_error(&old, "inline_body_mismatch").await?;
    let db = old;
    files::recover_historical_questions(&db).await?;
    let reader = Recipient::Principal {
        run_id: run,
        principal_id: "operator".into(),
    };
    assert!(
        files::list(&db, &reader).await?.is_empty(),
        "Damaged bytes cannot establish an approval ID"
    );
    assert!(files::open(&db, &reader, &unrelated, false)
        .await?
        .is_none());
    assert!(files::open(&db, &reader, &original, false).await?.is_none());
    assert_eq!(
        sqlx::query(replace_inline)
            .bind(correct.as_bytes())
            .bind(&digest)
            .execute(&db)
            .await?
            .rows_affected(),
        1
    );
    assert!(files::open(&db, &reader, &unrelated, true).await?.is_none());
    db.close().await;

    let db = pool(&url).await?;
    let listed = files::list(&db, &reader).await?;
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].version_id, original);
    assert_eq!(listed[0].sha256, digest);
    assert!(files::open(&db, &reader, &unrelated, true).await?.is_none());
    assert_eq!(
        files::open(&db, &reader, &original, true)
            .await?
            .unwrap()
            .content_text,
        Some(correct)
    );
    Ok(())
}

#[cfg(test)]
mod pg_fixture {
    include!(concat!(env!("CARGO_MANIFEST_DIR"), "/../db/src/test_postgres.rs"));
}

#[tokio::test]
async fn large_publication_list_reads_only_reachable_sources() -> Result<()> {
    use db::repos::{human_files as files, review_source_access::Recipient};
    use domain::review_context::SourceReference;
    let db = pool("").await?;
    let (run, stage) = run(&db).await?;
    let reader = Recipient::Principal {
        run_id: run,
        principal_id: "operator".into(),
    };
    let mut generation = 0;
    for key in ["a", "b"] {
        let batch: BTreeMap<_, _> = (0..513)
            .map(|i| (format!("source-{key}-{i}"), "fixture".to_owned()))
            .collect();
        let names = batch.keys().cloned().collect::<Vec<_>>();
        generation = accept(&db, run, &stage, generation, batch).await?;
        let sources = names
            .into_iter()
            .map(|name| {
                SourceReference {
                    run_id: run,
                    name,
                    producing_generation: generation,
                    source_sha256: db::evidence_spool::sha256_hex(b"fixture"),
                }
                .into()
            })
            .collect::<Vec<_>>();
        let mut tx = db.begin().await?;
        files::publish_tx(
            &mut tx,
            &files::Publication {
                run_id: run,
                key,
                title: key,
                approval_id: None,
                audience_principal: Some("operator"),
                sources: &sources,
                parts: &[files::PartInput {
                    title: key,
                    mime_type: "text/plain",
                    bytes: b"visible",
                }],
            },
        )
        .await?;
        tx.commit().await?;
    }
    let mut baseline = None;
    for range in [0..0, 0..100, 100..1000] {
        let added = range.end;
        if !range.is_empty() {
            let batch = range
                .map(|i| (format!("private-{i}"), "internal".to_owned()))
                .collect();
            generation = accept(&db, run, &stage, generation, batch).await?;
        }
        let visible = files::list(&db, &reader).await?;
        assert_eq!(visible.len(), 2);
        let visits = publication_cost(&db, run).await?;
        println!("P117 full list rows=2 sources=1026 added={added} postgres_visits={visits}");
        let measured = (visible.iter().map(|r| r.version_id.clone()).collect::<Vec<_>>(), visits);
        assert_eq!(baseline.get_or_insert_with(|| measured.clone()), &measured);
    }
    Ok(())
}
