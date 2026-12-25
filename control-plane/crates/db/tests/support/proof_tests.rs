use super::*;
use db::repos::{
    review_source_access::{self, PolicyRule, Recipient},
    workflow_outputs::proofs,
};
use futures_util::stream;
use sha2::{Digest, Sha256};

#[tokio::test]
async fn p117_proof_stream_exceeds_text_limit_and_survives_atomic_replay() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let url = format!("{}/proof.db", dir.path().display());
    let db = pool(&url).await?;
    let e = Execution::proof_producer(&db).await?;
    let bytes = vec![0xfe; 256 * 1024];
    let count = 257;
    let mut sha = Sha256::new();
    for _ in 0..count {
        sha.update(&bytes);
    }
    let digest = format!("{:x}", sha.finalize());
    let upload = proofs::Upload {
        run_id: e.run,
        stage: &e.stage,
        execution: &e.agent,
        base: 0,
        name: "a",
        proof: proofs::Proof {
            sha256: digest.clone(),
            byte_length: (count * bytes.len()) as u64,
        },
    };
    let stream = || stream::iter((0..count).map(|_| Ok::<_, ()>(&bytes)));
    let recipient = Recipient::Principal {
        run_id: e.run,
        principal_id: "operator".into(),
    };
    let value = proofs::upload(&db, &upload, stream(), || true).await?;
    let data = values(&[("a", &value), ("b", "companion")]);
    let req = e.request("binary", 0, &data);
    outputs::submit(&db, &req).await?;
    assert!(proofs::open(&db, recipient.clone(), 1, "a", &digest)
        .await
        .is_err());
    let prepared = outputs::prepare(&db, &req).await?;
    let mut tx = db.begin().await?;
    assert_eq!(outputs::commit_prepared_tx(&mut tx, &prepared).await?, 1);
    tx.rollback().await?;
    assert!(proofs::open(&db, recipient.clone(), 1, "a", &digest)
        .await
        .is_err());
    assert_eq!(outputs::current_generation(&db, e.run).await?, 0);
    db.close().await;
    let db = pool(&url).await?;
    assert_eq!(outputs::commit(&db, &req).await?, 1);
    db.close().await;
    let db = pool(&url).await?;
    assert_eq!(outputs::commit(&db, &req).await?, 1);
    assert_eq!(
        outputs::read_at(&db, e.run, "b", 1).await?.unwrap().content,
        "companion"
    );
    let mut reader = proofs::open(&db, recipient.clone(), 1, "a", &digest).await?;
    let mut downloaded = Sha256::new();
    let mut length = 0;
    while let Some(chunk) = reader.next_chunk().await? {
        assert!(chunk.len() <= 128 * 1024);
        length += chunk.len();
        downloaded.update(&chunk);
    }
    assert_eq!(length, count * bytes.len());
    assert_eq!(format!("{:x}", downloaded.finalize()), digest);
    let mut reader = proofs::open(&db, recipient.clone(), 1, "a", &digest).await?;
    assert!(reader.next_chunk().await?.is_some());
    review_source_access::configure(
        &db,
        e.run,
        0,
        &[PolicyRule {
            recipient: recipient.clone(),
            source_name: "a".into(),
            allowed: false,
        }],
    )
    .await?;
    assert!(reader.next_chunk().await.is_err());
    assert!(proofs::open(&db, recipient, 1, "a", &digest).await.is_err());
    Ok(())
}

#[tokio::test]
async fn p117_proof_interrupt_retry_and_wrong_execution_never_link_by_hash() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let url = format!("{}/proof.db", dir.path().display());
    let db = pool(&url).await?;
    let e = Execution::seed(&db).await?;
    let other = Execution::seed(&db).await?;
    let bytes = [0xffu8, 0x00, 0xf0];
    let hash = db::evidence_spool::sha256_hex(&bytes);
    let mut upload = proofs::Upload {
        run_id: e.run,
        stage: &e.stage,
        execution: &e.agent,
        base: 0,
        name: "a",
        proof: proofs::Proof {
            sha256: hash.clone(),
            byte_length: 3,
        },
    };
    let value = upload.proof.descriptor();
    let data = values(&[("a", &value)]);
    for frames in [
        vec![Ok(&bytes[..1]), Err(())],
        vec![Ok(&bytes[..2])],
        vec![Ok(&bytes[..]), Ok(&bytes[..1])],
        vec![Ok(&[1, 2, 3][..])],
    ] {
        assert!(proofs::upload(&db, &upload, stream::iter(frames), || true)
            .await
            .is_err());
    }
    let frames = || stream::iter([Ok::<_, ()>(&bytes)]);
    assert!(outputs::submit(&db, &e.request("premature", 0, &data))
        .await
        .is_err());
    upload.name = "other";
    assert!(proofs::upload(&db, &upload, frames(), || true)
        .await
        .is_err());
    upload.name = "a";
    assert_eq!(
        proofs::upload(&db, &upload, frames(), || true).await?,
        value
    );
    assert_eq!(
        proofs::upload(&db, &upload, frames(), || true).await?,
        value
    );
    upload.proof.byte_length = 2;
    assert!(proofs::upload(&db, &upload, frames(), || true)
        .await
        .is_err());
    assert!(outputs::submit(&db, &other.request("other", 0, &data))
        .await
        .is_err());
    assert!(outputs::commit(&db, &other.request("other", 0, &data))
        .await
        .is_err());
    assert!(outputs::commit(&db, &e.system_request("forged", 0, &data))
        .await
        .is_err());
    let path = db::session_store::connection::objects(&db)?
        .join("proofs")
        .join(hash);
    std::fs::write(path, [1, 2, 3])?;
    assert!(outputs::commit(&db, &e.request("damaged", 0, &data))
        .await
        .is_err());
    assert_eq!(outputs::current_generation(&db, e.run).await?, 0);
    Ok(())
}

#[tokio::test]
async fn p117_proof_reclaimed_execution_transfers_only_submitted_bytes() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let url = format!("{}/proof.db", dir.path().display());
    let db = pool(&url).await?;
    let mut e = Execution::proof_producer(&db).await?;
    // Recovery, unlike ordinary upload, revalidates the frozen execution.
    let workflow = r#"{"workflow":{"execution":{"artifact_transport":"versioned_api"}},"initial_state":"review","states":{"review":{}}}"#;
    let catalog = r#"{"catalog_snapshot_format_version":1,"agents":[{"id":"fred"}]}"#;
    sqlx::query("UPDATE runs SET workflow_snapshot_json=$1, workflow_snapshot_hash=$2,
                 catalog_snapshot_json=$3, catalog_snapshot_hash=$4 WHERE id=$5")
        .bind(workflow)
        .bind(db::evidence_spool::sha256_hex(workflow.as_bytes()))
        .bind(catalog)
        .bind(db::evidence_spool::sha256_hex(catalog.as_bytes()))
        .bind(e.run.to_string())
        .execute(&db)
        .await?;
    let bytes = [0xffu8, 0x00, 0xf0];
    let hash = db::evidence_spool::sha256_hex(&bytes);
    let mut upload = proofs::Upload {
        run_id: e.run,
        stage: &e.stage,
        execution: &e.agent,
        base: 0,
        name: "a",
        proof: proofs::Proof {
            sha256: hash.clone(),
            byte_length: 3,
        },
    };
    let frames = || stream::iter([Ok::<_, ()>(&bytes)]);
    let value = proofs::upload(&db, &upload, frames(), || true).await?;
    upload.name = "b";
    proofs::upload(&db, &upload, frames(), || true).await?;
    let data = values(&[("a", &value)]);
    outputs::submit(&db, &e.request("private", 0, &data)).await?;
    db.close().await;
    let db = pool(&url).await?;
    let old = e.agent.clone();
    let next = AgentExecutionId::new().to_string();
    sqlx::query("UPDATE agent_executions SET status='cancelled' WHERE id=$1")
        .bind(&old)
        .execute(&db)
        .await?;
    sqlx::query("UPDATE artifact_source_generation_claims SET claim_state='superseded',superseded_by_agent_execution_id=$1,superseded_at='now' WHERE agent_execution_id=$2")
        .bind(&next).bind(&old).execute(&db).await?;
    sqlx::query("INSERT INTO agent_executions(id,stage_execution_id,owner_id,agent_id,provider,status,started_at) VALUES ($1,$2,$3,'fred','test','running','now')")
        .bind(&next).bind(&e.stage).bind(&e.stage).execute(&db).await?;
    sqlx::query("UPDATE work_items SET attempt_count=2,payload_json=jsonb_set(jsonb_set(jsonb_set(payload_json::jsonb,'{workflow_output_execution}',to_jsonb($1::text)),'{p058_claimed,agent_execution_id}',to_jsonb($2::text)),'{p058_claimed,artifact_claim_key,agent_execution_id}',to_jsonb($2::text))::text WHERE id=$3")
        .bind(&next).bind(&next).bind(&old).execute(&db).await?;
    sqlx::query("INSERT INTO artifact_source_generation_claims(run_id,owner_id,stage_execution_id,agent_execution_id,source_work_item_id,created_at,updated_at) VALUES ($1,$2,$2,$3,$4,'now','now')")
        .bind(e.run.to_string()).bind(&e.stage).bind(&next).bind(&old).execute(&db).await?;
    assert!(outputs::commit(&db, &e.request("previous", 0, &data))
        .await
        .is_err());
    e.agent = next;
    assert!(
        outputs::interrupted_submission(&db, e.run, &e.stage, "foreign", &e.agent, 0)
            .await
            .is_err()
    );
    assert!(
        outputs::interrupted_submission(&db, e.run, &e.stage, &old, &e.agent, 1)
            .await
            .is_err()
    );
    assert!(outputs::submit(&db, &e.request("before", 0, &data))
        .await
        .is_err());
    for _ in 0..2 {
        let draft = outputs::interrupted_submission(&db, e.run, &e.stage, &old, &e.agent, 0)
            .await?
            .unwrap();
        assert_eq!(draft.outputs, data);
    }
    assert!(
        outputs::submit(&db, &e.request("other", 0, &values(&[("b", &value)])))
            .await
            .is_err()
    );
    let mut original = e.request("private", 0, &data);
    original.agent_execution_id = Some(&old);
    assert_eq!(
        outputs::accepted_submission_generation(&db, &original, "operator").await?,
        None
    );
    let key = format!("restore:{old}:{}", e.agent);
    let req = e.request(&key, 0, &data);
    outputs::submit(&db, &req).await?;
    assert_eq!(outputs::commit(&db, &req).await?, 1);
    assert_eq!(outputs::commit(&db, &req).await?, 1);
    outputs::submit(&db, &original).await?;
    assert_eq!(
        outputs::accepted_submission_generation(&db, &original, "operator").await?,
        Some(1)
    );
    sqlx::query("DELETE FROM workflow_output_recovery_sources WHERE run_id=$1")
        .bind(e.run.to_string())
        .execute(&db)
        .await?;
    assert_eq!(
        outputs::accepted_submission_generation(&db, &original, "operator").await?,
        None,
        "an idempotency key shaped like a restore is insufficient"
    );
    let reader = Recipient::Principal {
        run_id: e.run,
        principal_id: "operator".into(),
    };
    assert_eq!(
        proofs::open(&db, reader, 1, "a", &hash)
            .await?
            .next_chunk()
            .await?
            .unwrap(),
        bytes
    );
    Ok(())
}

#[tokio::test]
async fn p117_proof_headers_and_human_metadata_require_fresh_release() -> Result<()> {
    use db::repos::human_files as files;
    let dir = tempfile::tempdir()?;
    let db = pool(&format!(
        "{}/access.db",
        dir.path().display()
    ))
    .await?;
    let e = Execution::proof_producer(&db).await?;
    let bytes = b"private bytes";
    let digest = db::evidence_spool::sha256_hex(bytes);
    let req = proofs::Upload {
        run_id: e.run,
        stage: &e.stage,
        execution: &e.agent,
        base: 0,
        name: "a",
        proof: proofs::Proof {
            sha256: digest.clone(),
            byte_length: bytes.len() as u64,
        },
    };
    let value = proofs::upload(&db, &req, stream::iter([Ok::<_, ()>(&bytes[..])]), || true).await?;
    let data = values(&[("a", &value)]);
    let command = e.request("release", 0, &data);
    outputs::submit(&db, &command).await?;
    assert_eq!(outputs::commit(&db, &command).await?, 1);
    let recipient = Recipient::Principal {
        run_id: e.run,
        principal_id: "operator".into(),
    };
    let id = files::present_proof(&db, &recipient, 1, "a", &digest, || true).await?;
    let admissions = || async {
        sqlx::query_scalar::<_, i64>(
            "SELECT COUNT(*) FROM public.principal_release_admissions WHERE store_id=current_setting('chainworks.store_id') AND run_id=$1",
        )
        .bind(e.run.to_string())
        .fetch_one(&db)
        .await
    };
    let before = admissions().await?;
    let mut machine = proofs::open(&db, recipient.clone(), 1, "a", &digest).await?;
    assert_eq!(admissions().await?, before + 1);
    assert_eq!(files::list(&db, &recipient).await?.len(), 1);
    assert_eq!(admissions().await?, before + 2);
    assert!(files::open(&db, &recipient, &id, false).await?.is_some());
    assert_eq!(admissions().await?, before + 3);
    assert!(files::component(&db, &recipient, &id, "0").await?.is_some());
    assert_eq!(admissions().await?, before + 4);
    let mut human = files::stream(&db, &recipient, &id, "0").await?.unwrap();
    assert_eq!(admissions().await?, before + 5);
    // Even an otherwise permissive replacement invalidates the old receipts.
    assert_eq!(
        review_source_access::configure(&db, e.run, 0, &[]).await?,
        1
    );
    assert!(machine.next_chunk().await.is_err());
    assert!(human.next_chunk().await.is_err());
    assert_eq!(admissions().await?, before + 5);
    let mut fresh = proofs::open(&db, recipient.clone(), 1, "a", &digest).await?;
    assert_eq!(fresh.next_chunk().await?.unwrap(), bytes);
    assert_eq!(
        files::read_chunk(&db, &recipient, &id, "0", 0).await?,
        bytes
    );
    Ok(())
}
