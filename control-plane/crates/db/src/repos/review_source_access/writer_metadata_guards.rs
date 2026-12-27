use super::*;

pub(super) async fn check(
    f: &Fixture,
    mode: Mode,
    sources: &[SourceProvenance],
) -> Result<AuthorizationReceipt> {
    let mut tx =
        crate::writer::begin_repository_transaction(&f.pool, "review_storage.search_snapshot")
            .await?;
    let result = match mode {
        Mode::Direct => authorize_sources_conn(&mut tx, &f.recipient, sources).await,
        Mode::Queued => authorize_sources_queued(&mut tx, &f.recipient, sources).await,
        Mode::UnbatchedQueued => {
            authorize_sources_read(
                &mut Reader::queued_without_input_batch(&mut tx),
                &f.recipient,
                sources,
            )
            .await
        }
    };
    tx.rollback().await?;
    result
}

pub(super) async fn equal(
    f: &Fixture,
    sources: &[SourceProvenance],
) -> Result<AuthorizationReceipt> {
    let direct = check(f, Mode::Direct, sources).await?;
    let control = check(f, Mode::UnbatchedQueued, sources).await?;
    let queued = check(f, Mode::Queued, sources).await?;
    ensure!(
        direct == queued && direct == control,
        "direct/queued receipts or source order differ"
    );
    Ok(direct)
}

fn error_is(result: Result<AuthorizationReceipt>, expected: &str) -> Result<()> {
    let error = result.expect_err("authorization unexpectedly allowed damaged provenance");
    ensure!(
        error
            .downcast_ref::<AccessError>()
            .is_some_and(|error| error.to_string() == expected),
        "expected {expected}, got {error:#}"
    );
    Ok(())
}

pub(super) async fn denied(
    f: &Fixture,
    sources: &[SourceProvenance],
    expected: &str,
) -> Result<()> {
    for mode in [Mode::Direct, Mode::UnbatchedQueued, Mode::Queued] {
        error_is(check(f, mode, sources).await, expected)?;
    }
    Ok(())
}

struct Actor {
    recipient: Recipient,
    root: SourceProvenance,
    earlier: SourceProvenance,
    later: SourceProvenance,
}

async fn actor(f: &Fixture) -> Result<Actor> {
    let mut roots: Vec<_> = f
        .sources
        .iter()
        .filter_map(|root| match root {
            SourceProvenance::WorkflowOutput { source } => Some(source.clone()),
            _ => None,
        })
        .collect();
    roots.sort_by_key(|source| source.producing_generation);
    for root in &roots {
        let Some(earlier) = roots
            .iter()
            .find(|source| source.producing_generation < root.producing_generation)
        else {
            continue;
        };
        let Some(later) = roots
            .iter()
            .rev()
            .find(|source| source.producing_generation > root.producing_generation)
        else {
            continue;
        };
        let row: Option<(String, String, String)> = sqlx::query_as(
            "SELECT g.stage_execution_id,g.agent_execution_id,a.agent_id FROM workflow_output_generations g JOIN agent_executions a ON a.id=g.agent_execution_id AND a.stage_execution_id=g.stage_execution_id WHERE g.run_id=$1 AND g.generation=$2",
        ).bind(f.recipient.run_id().to_string()).bind(root.producing_generation).fetch_optional(&f.pool).await?;
        if let Some((stage, execution, role)) = row {
            return Ok(Actor {
                recipient: Recipient::Agent {
                    run_id: f.recipient.run_id(),
                    stage_execution_id: stage,
                    role_id: role,
                    agent_execution_id: execution,
                },
                root: root.clone().into(),
                earlier: earlier.clone().into(),
                later: later.clone().into(),
            });
        }
    }
    anyhow::bail!("pinned graph lacks a genuine producer with earlier/later accepted sources")
}

async fn raw_admission(
    conn: &mut PgConnection,
    run: RunId,
    recipient: &str,
    body: &str,
) -> Result<()> {
    sqlx::query("INSERT INTO review_source_release_admissions(admission_id,run_id,recipient_json,policy_version,sources_json,admitted_at) VALUES($1,$2,$3,0,$4,'controlled fault fixture')")
        .bind(uuid::Uuid::new_v4().to_string()).bind(run.to_string()).bind(recipient).bind(body).execute(conn).await?;
    Ok(())
}

async fn admit_tx(f: &Fixture) -> Result<crate::writer::QueuedTransaction> {
    crate::writer::begin_repository_transaction(&f.pool, "review_source_access.admit_release")
        .await
}

pub(super) async fn seed_run(
    idea_title: &str,
    stage_label: &str,
    commit_key: &str,
    outputs: &std::collections::BTreeMap<String, String>,
) -> Result<(PgPool, Arc<crate::writer::DbWriter>, RunId, String, i64)> {
    use crate::repos::workflow_outputs::{self, CommitOutputs};
    let pool = crate::pg_fixture::configured("", 1, |p| p.min_connections(1)).await?;
    let writer = Arc::new(crate::writer::DbWriter::new(pool.clone()));
    crate::writer::register_shared_writer(&pool, writer.clone()).await?;
    let run = RunId::new();
    let idea = uuid::Uuid::new_v4().to_string();
    let stage = uuid::Uuid::new_v4().to_string();
    sqlx::query("INSERT INTO ideas(id,title,body,created_at) VALUES($1,$2,$2,'now')")
        .bind(&idea)
        .bind(idea_title)
        .execute(&pool)
        .await?;
    sqlx::query("INSERT INTO runs(id,idea_id,status,workflow_id,workflow_title,workspace_root,artifact_root,started_at) VALUES($1,$2,'running','fixture','fixture','unused','unused','now')")
        .bind(run.to_string())
        .bind(idea)
        .execute(&pool)
        .await?;
    sqlx::query("INSERT INTO stage_executions(id,run_id,stage_id,label,status,started_at) VALUES($1,$2,$3,$3,'running','now')")
        .bind(&stage)
        .bind(run.to_string())
        .bind(stage_label)
        .execute(&pool)
        .await?;
    let generation = workflow_outputs::commit(
        &pool,
        &CommitOutputs {
            run_id: run,
            stage_execution_id: &stage,
            agent_execution_id: None,
            expected_generation: 0,
            idempotency_key: commit_key,
            inputs: &[],
            outputs,
        },
    )
    .await?;
    Ok((pool, writer, run, stage, generation))
}

#[tokio::test]
#[ignore = "uses the hash-verified original run-13 on a private SQLite copy"]
async fn queued_writer_guards_validate_every_full_recipient() -> Result<()> {
    let f = Fixture::pinned().await?;
    let a = actor(&f).await?;
    equal(&f, std::slice::from_ref(&a.root)).await?;
    let mut invalid = a.recipient.clone();
    if let Recipient::Agent { role_id, .. } = &mut invalid {
        *role_id = "unbound-second-role".into();
    }
    let mut tx = admit_tx(&f).await?;
    raw_admission(
        &mut tx,
        f.recipient.run_id(),
        &serde_json::to_string(&invalid)?,
        &serde_json::to_string(&vec![a.earlier])?,
    )
    .await?;
    tx.commit().await?;
    denied(&f, std::slice::from_ref(&a.root), "not_found").await?;
    f.close().await;
    Ok(())
}

#[tokio::test]
#[ignore = "uses the hash-verified original run-13 on private PostgreSQL restores"]
async fn queued_writer_guards_refresh_frontier_between_calls_and_inside_transaction() -> Result<()>
{
    for same_transaction in [false, true] {
        let f = Fixture::pinned().await?;
        let a = actor(&f).await?;
        let roots = vec![a.root];
        let first = equal(&f, &roots).await?;
        if same_transaction {
            let mut tx = admit_tx(&f).await?;
            ensure!(authorize_sources_queued(&mut tx, &f.recipient, &roots).await? == first);
            // A genuine actor reads a genuine later publication through the
            // existing core and admission writer. Such a later read must not
            // retroactively become an earlier output's accepted provenance.
            let declared = vec![a.later];
            let receipt = authorize_sources_conn(&mut tx, &a.recipient, &declared).await?;
            record_admission(&mut tx, &receipt, &declared).await?;
            let current = authorize_sources_queued(&mut tx, &f.recipient, &roots).await;
            error_is(current, "not_found")?;
            error_is(
                authorize_sources_conn(&mut tx, &f.recipient, &roots).await,
                "not_found",
            )?;
            tx.rollback().await?;
        } else {
            let receipt = admit_source_release(&f.pool, &a.recipient, &[a.later], None).await?;
            ensure!(
                receipt.policy_version == first.policy_version,
                "frontier fixture changed policy"
            );
            denied(&f, &roots, "not_found").await?;
        }
        f.close().await;
    }
    Ok(())
}

#[tokio::test]
#[ignore = "uses the hash-verified original run-13 on a private SQLite copy"]
async fn queued_writer_guards_keep_generation_hash_and_denial_order() -> Result<()> {
    let f = Fixture::pinned().await?;
    let rows: Vec<(i64, String, String, String, String)> = sqlx::query_as(
        "SELECT p.generation,p.name,v.name,v.sha256,p.source_sha256 FROM workflow_output_input_provenance p JOIN workflow_output_versions v USING(run_id,generation) WHERE p.run_id=$1 AND p.kind='workflow_output' AND p.source_sha256 IS NOT NULL ORDER BY p.generation,p.name,v.name",
    ).bind(f.recipient.run_id().to_string()).fetch_all(&f.pool).await?;
    let pair = rows
        .iter()
        .enumerate()
        .find_map(|(i, a)| {
            rows[i + 1..]
                .iter()
                .find(|b| a.0 != b.0 && a.1 == b.1 && a.4 != b.4)
                .map(|b| (a.clone(), b.clone()))
        })
        .context("pinned graph lacks distinct generations of the same declared input")?;
    let root = |row: &(i64, String, String, String, String)| {
        SourceProvenance::from(SourceReference {
            run_id: f.recipient.run_id(),
            name: row.2.clone(),
            producing_generation: row.0,
            source_sha256: row.3.clone(),
        })
    };
    let roots = vec![root(&pair.0), root(&pair.1)];
    equal(&f, &roots).await?;
    // Keep accepted input-provenance rows immutable. Exact successful receipts
    // above cover distinct generations/bases; now damage only the untrusted
    // caller's second expected output hash.
    let mut damaged = roots.clone();
    if let SourceProvenance::WorkflowOutput { source } = &mut damaged[1] {
        source.source_sha256 = "0".repeat(64);
    }
    denied(&f, &damaged, "integrity_mismatch").await?;
    configure(
        &f.pool,
        f.recipient.run_id(),
        0,
        &[PolicyRule {
            recipient: f.recipient.clone(),
            source_name: pair.1 .1,
            allowed: false,
        }],
    )
    .await?;
    denied(&f, &damaged, "not_found").await?;
    f.close().await;
    Ok(())
}

#[tokio::test]
#[ignore = "uses the hash-verified original run-13 on a private SQLite copy"]
async fn queued_writer_guards_reject_missing_and_malformed_metadata() -> Result<()> {
    let f = Fixture::pinned().await?;
    let mut missing = f.sources[0].clone();
    if let SourceProvenance::WorkflowOutput { source } = &mut missing {
        source.name.push_str("_missing_exact_metadata");
    }
    denied(&f, &[missing], "not_found").await?;
    let a = actor(&f).await?;
    equal(&f, std::slice::from_ref(&a.root)).await?;
    let mut tx = admit_tx(&f).await?;
    raw_admission(
        &mut tx,
        f.recipient.run_id(),
        &serde_json::to_string(&a.recipient)?,
        "{",
    )
    .await?;
    tx.commit().await?;
    denied(&f, &[a.root], "not_found").await?;
    f.close().await;
    Ok(())
}

#[tokio::test]
#[ignore = "uses the hash-verified original run-13 on private PostgreSQL restores"]
async fn queued_writer_guards_keep_existing_frontier_row_and_byte_limits() -> Result<()> {
    for oversized_bytes in [false, true] {
        let f = Fixture::pinned().await?;
        let a = actor(&f).await?;
        let recipient = serde_json::to_string(&a.recipient)?;
        let mut tx = admit_tx(&f).await?;
        if oversized_bytes {
            raw_admission(
                &mut tx,
                f.recipient.run_id(),
                &recipient,
                &format!("{}[]", " ".repeat(4 * 1024 * 1024 + 1024)),
            )
            .await?;
        } else {
            for _ in 0..1025 {
                raw_admission(&mut tx, f.recipient.run_id(), &recipient, "[]").await?;
            }
        }
        tx.commit().await?;
        denied(&f, &[a.root], "not_found").await?;
        f.close().await;
    }
    Ok(())
}

#[tokio::test]
#[ignore = "uses the hash-verified original run-13 on a private SQLite copy"]
async fn queued_writer_guards_fall_back_for_large_valid_metadata() -> Result<()> {
    let f = Fixture::pinned().await?;
    let a = actor(&f).await?;
    let roots = vec![a.root];
    let before = equal(&f, &roots).await?;
    let mut tx = admit_tx(&f).await?;
    let declared = vec![a.earlier; 1000];
    let receipt = authorize_sources_conn(&mut tx, &a.recipient, &declared[..1]).await?;
    // Each array stays below the existing 1024-record limit; their combined
    // raw snapshot exceeds memo capacity but remains below the 4MiB budget.
    for _ in 0..3 {
        record_admission(&mut tx, &receipt, &declared).await?;
    }
    tx.commit().await?;
    let after = equal(&f, &roots).await?;
    ensure!(
        before == after,
        "cache capacity changed accepted provenance"
    );
    f.close().await;
    Ok(())
}

#[tokio::test]
async fn queued_writer_guards_fall_back_after_many_exact_input_keys() -> Result<()> {
    use crate::repos::workflow_outputs::{self, CommitOutputs};
    use std::collections::BTreeMap;
    let inputs = vec!["basis_a".to_owned(), "basis_b".to_owned()];
    let outputs = BTreeMap::from([
        (inputs[0].clone(), "a".into()),
        (inputs[1].clone(), "b".into()),
    ]);
    let (pool, writer, run, stage, _) =
        seed_run("metadata fixture", "fixture", "basis", &outputs).await?;
    let mut sources = Vec::new();
    for n in 0..150 {
        let name = format!("metadata_{n}");
        let body = format!("accepted {n}");
        let generation = workflow_outputs::commit(
            &pool,
            &CommitOutputs {
                run_id: run,
                stage_execution_id: &stage,
                agent_execution_id: None,
                expected_generation: n + 1,
                idempotency_key: &name,
                inputs: &inputs,
                outputs: &BTreeMap::from([(name.clone(), body.clone())]),
            },
        )
        .await?;
        sources.push(
            SourceReference {
                run_id: run,
                name,
                producing_generation: generation,
                source_sha256: crate::evidence_spool::sha256_hex(body.as_bytes()),
            }
            .into(),
        );
    }
    let count: i64 =
        sqlx::query_scalar("SELECT count(*) FROM workflow_output_input_provenance WHERE run_id=$1")
            .bind(run.to_string())
            .fetch_one(&pool)
            .await?;
    ensure!(
        count == 300,
        "fixture did not exceed the combined 256-key memo bound"
    );
    let f = Fixture {
        cleanup:None,
        pool,
        writer,
        recipient: Recipient::Principal {
            run_id: run,
            principal_id: "reader".into(),
        },
        sources,
    };
    let receipt = equal(&f, &f.sources).await?;
    ensure!(
        receipt.sources.len() == 152,
        "capacity fallback lost exact accepted sources"
    );
    f.close().await;
    Ok(())
}
