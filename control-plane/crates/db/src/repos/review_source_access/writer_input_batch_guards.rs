use super::{
    guards::{check, denied, equal},
    *,
};
use crate::repos::workflow_outputs::{self, CommitOutputs};
use std::collections::BTreeMap;

/// A real basis publication followed by explicitly constructed historical disk
/// metadata. This permits corrupt receipt INSERTs without modifying accepted
/// provenance, disabling its triggers, or creating any access grant/admission.
async fn historical(inputs: &[String], basis_names: &[String]) -> Result<Fixture> {
    let pool=crate::pg_fixture::configured("",1,|p|p.min_connections(1)).await?;
    let writer = Arc::new(crate::writer::DbWriter::new(pool.clone()));
    crate::writer::register_shared_writer(&pool, writer.clone()).await?;
    let run = RunId::new();
    let idea = uuid::Uuid::new_v4().to_string();
    let stage = uuid::Uuid::new_v4().to_string();
    sqlx::query("INSERT INTO ideas(id,title,body,created_at) VALUES($1,'batch fixture','batch fixture','now')").bind(&idea).execute(&pool).await?;
    sqlx::query("INSERT INTO runs(id,idea_id,status,workflow_id,workflow_title,workspace_root,artifact_root,started_at) VALUES($1,$2,'running','fixture','fixture','unused','unused','now')")
        .bind(run.to_string()).bind(idea).execute(&pool).await?;
    sqlx::query("INSERT INTO stage_executions(id,run_id,stage_id,label,status,started_at) VALUES($1,$2,'fixture','fixture','running','now')")
        .bind(&stage).bind(run.to_string()).execute(&pool).await?;
    let outputs = basis_names
        .iter()
        .map(|name| (name.clone(), format!("real basis {name}")))
        .collect::<BTreeMap<_, _>>();
    let generation = workflow_outputs::commit(
        &pool,
        &CommitOutputs {
            run_id: run,
            stage_execution_id: &stage,
            agent_execution_id: None,
            expected_generation: 0,
            idempotency_key: "real basis",
            inputs: &[],
            outputs: &outputs,
        },
    )
    .await?;
    ensure!(generation == 1);
    let sha: String = sqlx::query_scalar(
        "SELECT sha256 FROM workflow_output_versions WHERE run_id=$1 AND generation=1 AND name=$2",
    )
    .bind(run.to_string())
    .bind(&basis_names[0])
    .fetch_one(&pool)
    .await?;
    sqlx::query("INSERT INTO workflow_output_generations(run_id,generation,stage_execution_id,base_generation,inputs_json,idempotency_key,request_hash,created_at) VALUES($1,2,$2,1,$3,'controlled historical fixture',$4,'now')")
        .bind(run.to_string()).bind(stage).bind(serde_json::to_string(inputs)?).bind("0".repeat(64)).execute(&pool).await?;
    sqlx::query("INSERT INTO workflow_output_versions(run_id,generation,name,sha256) VALUES($1,2,'historical_wrapper',$2)")
        .bind(run.to_string()).bind(&sha).execute(&pool).await?;
    Ok(Fixture {
        cleanup:None,
        pool,
        writer,
        recipient: Recipient::Principal {
            run_id: run,
            principal_id: "reader".into(),
        },
        sources: vec![SourceReference {
            run_id: run,
            name: "historical_wrapper".into(),
            producing_generation: 2,
            source_sha256: sha,
        }
        .into()],
    })
}

async fn receipt(f: &Fixture, name: &str, basis: &str, malformed_generation: bool) -> Result<()> {
    let hash: String = sqlx::query_scalar(
        "SELECT sha256 FROM workflow_output_versions WHERE run_id=$1 AND generation=1 AND name=$2",
    )
    .bind(f.recipient.run_id().to_string())
    .bind(name)
    .fetch_one(&f.pool)
    .await?;
    // A numeric literal 0.5 would be rounded to 1 by the bigint
    // assignment cast. PostgreSQL rejects malformed integer text at
    // ingestion. A damaged persisted edge must still lose to denial.
    let hash = if malformed_generation {
        let rejected = sqlx::query(
            "INSERT INTO workflow_output_input_provenance(run_id,generation,name,kind,source_generation,source_sha256,basis_json)
             VALUES($1,2,$2,'workflow_output',$3::text::bigint,$4,$5)",
        ).bind(f.recipient.run_id().to_string()).bind(name).bind("0.5").bind(&hash)
            .bind(basis).execute(&f.pool).await.unwrap_err();
        assert_eq!(rejected.as_database_error().and_then(|e| e.code()).as_deref(),Some("22P02"));
        "d".repeat(64)
    } else { hash };
    let query = "INSERT INTO workflow_output_input_provenance(run_id,generation,name,kind,source_generation,source_sha256,basis_json)
                 VALUES($1,2,$2,'workflow_output',1,$3,$4)";
    sqlx::query(query)
        .bind(f.recipient.run_id().to_string())
        .bind(name)
        .bind(hash)
        .bind(basis)
        .execute(&f.pool)
        .await?;
    Ok(())
}

fn names() -> Vec<String> {
    vec!["basis_a".into(), "basis_b".into()]
}

async fn policy(f: &Fixture, name: &str, expected: i64) -> Result<()> {
    configure(
        &f.pool,
        f.recipient.run_id(),
        expected,
        &[PolicyRule {
            recipient: f.recipient.clone(),
            source_name: name.into(),
            allowed: false,
        }],
    )
    .await?;
    Ok(())
}

#[tokio::test]
async fn queued_writer_batch_guards_defer_future_decode_and_keep_denial_order() -> Result<()> {
    // Future bad storage must not preempt the current denied input, or a later
    // denial after an earlier valid input and forged wrapper integrity hash.
    for denied_index in [0, 1] {
        let inputs = names();
        let f = historical(&inputs, &inputs).await?;
        receipt(&f, &inputs[0], "{}", false).await?;
        receipt(&f, &inputs[1], "{}", true).await?;
        policy(&f, &inputs[denied_index], 0).await?;
        let mut roots = f.sources.clone();
        if let SourceProvenance::WorkflowOutput { source } = &mut roots[0] {
            source.source_sha256 = "f".repeat(64);
        }
        denied(&f, &roots, "not_found").await?;
        f.close().await;
    }
    let inputs = names();
    let f = historical(&inputs, &inputs).await?;
    receipt(&f, &inputs[0], "{}", false).await?;
    receipt(&f, &inputs[1], "{}", true).await?;
    denied(&f, &f.sources, "integrity_mismatch").await?;
    f.close().await;
    Ok(())
}

#[tokio::test]
async fn queued_writer_batch_guards_keep_exact_scope_and_missing_fallback() -> Result<()> {
    let inputs = names();
    let f = historical(&inputs, &inputs).await?;
    // A historically absent kind receipt still resolves by the old exact
    // publication lookup. Undeclared corrupt rows must not become inputs.
    receipt(&f, &inputs[0], "{}", false).await?;
    let before = equal(&f, &f.sources).await?;
    sqlx::query("INSERT INTO workflow_output_input_provenance(run_id,generation,name,kind,source_generation,source_sha256,basis_json) VALUES($1,2,'undeclared','workflow_output',1,$2,'{')")
        .bind(f.recipient.run_id().to_string()).bind("0".repeat(64)).execute(&f.pool).await?;
    ensure!(
        equal(&f, &f.sources).await? == before,
        "undeclared row changed graph"
    );
    // Existing name under another exact generation is not the current edge.
    sqlx::query("INSERT INTO workflow_output_input_provenance(run_id,generation,name,kind,source_generation,source_sha256,basis_json) VALUES($1,1,$2,'missing_required',NULL,NULL,'{')")
        .bind(f.recipient.run_id().to_string()).bind(&inputs[1]).execute(&f.pool).await?;
    ensure!(
        equal(&f, &f.sources).await? == before,
        "foreign generation row changed graph"
    );
    let other_run = RunId::new();
    let other_stage = uuid::Uuid::new_v4().to_string();
    sqlx::query("INSERT INTO runs(id,idea_id,status,workflow_id,workflow_title,workspace_root,artifact_root,started_at) SELECT $1,idea_id,'running','fixture','fixture','unused','unused','now' FROM runs WHERE id=$2")
        .bind(other_run.to_string()).bind(f.recipient.run_id().to_string()).execute(&f.pool).await?;
    sqlx::query("INSERT INTO stage_executions(id,run_id,stage_id,label,status,started_at) VALUES($1,$2,'foreign fixture','foreign fixture','running','now')")
        .bind(&other_stage).bind(other_run.to_string()).execute(&f.pool).await?;
    sqlx::query("INSERT INTO workflow_output_generations(run_id,generation,stage_execution_id,base_generation,inputs_json,idempotency_key,request_hash,created_at) VALUES($1,2,$2,1,'[]','foreign fixture',$3,'now')")
        .bind(other_run.to_string()).bind(other_stage).bind("0".repeat(64)).execute(&f.pool).await?;
    sqlx::query("INSERT INTO workflow_output_input_provenance(run_id,generation,name,kind,source_generation,source_sha256,basis_json) VALUES($1,2,$2,'workflow_output',1,$3,'{')")
        .bind(other_run.to_string()).bind(&inputs[1]).bind("0".repeat(64)).execute(&f.pool).await?;
    ensure!(
        equal(&f, &f.sources).await? == before,
        "foreign run changed graph"
    );
    // No absent-row memo survives a call, even within the SAME writer tx.
    let mut tx =
        crate::writer::begin_repository_transaction(&f.pool, "review_storage.search_snapshot")
            .await?;
    ensure!(authorize_sources_queued(&mut tx, &f.recipient, &f.sources).await? == before);
    sqlx::query("INSERT INTO workflow_output_input_provenance(run_id,generation,name,kind,source_generation,source_sha256,basis_json) VALUES($1,2,$2,'missing_required',NULL,NULL,'{}')")
        .bind(f.recipient.run_id().to_string()).bind(&inputs[1]).execute(&mut **tx).await?;
    for mode in [Mode::Direct, Mode::Queued, Mode::UnbatchedQueued] {
        let result = match mode {
            Mode::Direct => authorize_sources_conn(&mut tx, &f.recipient, &f.sources).await,
            Mode::Queued => authorize_sources_queued(&mut tx, &f.recipient, &f.sources).await,
            Mode::UnbatchedQueued => {
                authorize_sources_read(
                    &mut Reader::queued_without_input_batch(&mut tx),
                    &f.recipient,
                    &f.sources,
                )
                .await
            }
        };
        ensure!(matches!(
            result
                .err()
                .and_then(|error| error.downcast::<AccessError>().ok()),
            Some(AccessError::NotFound)
        ));
    }
    tx.rollback().await?;
    f.close().await;
    Ok(())
}

#[tokio::test]
async fn queued_writer_batch_guards_fall_back_for_large_basis_and_many_names() -> Result<()> {
    let inputs = names();
    let f = historical(&inputs, &inputs).await?;
    receipt(&f, &inputs[0], "{}", false).await?;
    // Valid payload beyond speculative capacity must be read exactly on its
    // edge, never truncated/treated as missing or made a new rejection.
    let huge = format!("{}{{}}", " ".repeat(300 * 1024));
    receipt(&f, &inputs[1], &huge, false).await?;
    ensure!(equal(&f, &f.sources).await?.sources.len() == 3);
    policy(&f, &inputs[1], 0).await?;
    denied(&f, &f.sources, "not_found").await?;
    f.close().await;
    // Both the largest optional batch and capacity fallback remain legal.
    for count in [256, 257] {
        let inputs = (0..count).map(|i| format!("basis_{i}")).collect::<Vec<_>>();
        let f = historical(&inputs, &inputs).await?;
        for name in &inputs {
            receipt(&f, name, "{}", false).await?;
        }
        ensure!(equal(&f, &f.sources).await?.sources.len() == count + 1);
        f.close().await;
    }
    Ok(())
}

#[tokio::test]
#[ignore = "uses an isolated process for the actual SQLx completion observer"]
async fn queued_writer_batch_guards_measure_lazy_scope_and_oversize_fallback() -> Result<()> {
    let work = Arc::new(Work::default());
    tracing::subscriber::set_global_default(QueryCounter(work.clone()))
        .map_err(|error| anyhow::anyhow!("isolated query observer unavailable: {error}"))?;
    let inputs = names();
    let f = historical(&inputs, &inputs).await?;
    receipt(&f, &inputs[0], "{}", false).await?;
    receipt(
        &f,
        &inputs[1],
        &format!("{}{{}}", " ".repeat(300 * 1024)),
        false,
    )
    .await?;
    let control = measured(&f, &work, Mode::UnbatchedQueued).await?;
    ensure!(work.scalar_inputs.load(Ordering::SeqCst) == 2);
    let candidate = measured(&f, &work, Mode::Queued).await?;
    ensure!(candidate.0 == control.0);
    ensure!(
        work.input_batches.load(Ordering::SeqCst) == 1
            && work.batch_rows.load(Ordering::SeqCst) == 1,
        "oversized future basis was materialized by optional batch"
    );
    ensure!(
        work.scalar_inputs.load(Ordering::SeqCst) == 1,
        "oversized row did not use original scalar fallback"
    );
    policy(&f, &inputs[0], 0).await?;
    let denied = measured(&f, &work, Mode::Queued).await;
    ensure!(matches!(
        denied
            .err()
            .and_then(|error| error.downcast::<AccessError>().ok()),
        Some(AccessError::NotFound)
    ));
    ensure!(
        work.input_batches.load(Ordering::SeqCst) == 0
            && work.scalar_inputs.load(Ordering::SeqCst) == 0,
        "optional batch ran before current input policy denial"
    );
    f.close().await;
    Ok(())
}

#[tokio::test]
async fn queued_writer_batch_guards_preserve_duplicate_budget_and_policy_freshness() -> Result<()> {
    let basis = names();
    for count in [1024, 1025] {
        let inputs = (0..count).map(|i| basis[i % 2].clone()).collect::<Vec<_>>();
        let f = historical(&inputs, &basis).await?;
        for name in &basis {
            receipt(&f, name, "{}", false).await?;
        }
        if count == 1024 {
            let first = equal(&f, &f.sources).await?;
            ensure!(
                first.sources.len() == 3,
                "duplicates changed exact graph source order"
            );
            policy(&f, &basis[1], 0).await?;
            denied(&f, &f.sources, "not_found").await?;
        } else {
            denied(&f, &f.sources, "not_found").await?;
        }
        f.close().await;
    }
    Ok(())
}
