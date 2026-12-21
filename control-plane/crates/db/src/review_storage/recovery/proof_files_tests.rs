use super::*;
use crate::repos::{
    review_source_access::Recipient,
    workflow_outputs::{self as outputs, proofs, CommitOutputs},
};
use domain::ids::{AgentExecutionId, IdeaId, StageExecutionId};
use futures_util::stream;

include!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/support/workflow_execution.rs"
));

async fn upload_fixture(
    pool: &PgPool,
    e: &Execution,
    bytes: &[u8],
) -> Result<(String, String)> {
    let digest = sha256_hex(bytes);
    let upload = proofs::Upload {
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
    let descriptor =
        proofs::upload(pool, &upload, stream::iter([Ok::<_, ()>(bytes)]), || true).await?;
    Ok((digest, descriptor))
}


fn point(m: &RecoveryManifest) -> Result<cold::RecoveryPoint> {
    ensure!(m.contract=="postgresql_execution_backup_v3",StorageError::Integrity);
    Ok(cold::RecoveryPoint { owner:m.store_id.parse()?,seal:m.seal.clone(),current:m.witness.clone() })
}

async fn inspect_into(path: &Path, m: &RecoveryManifest, objects: &Path) -> Result<sessions::Snapshot> {
    let owner=cold::Owner::fresh(point(m)?.owner)?;
    let dir=path.join("execution");
    let (image,_)=cold::Archive::new(&dir,&owner)?
        .repair_source(&m.seal,&m.witness,objects).await?;
    cold::verify_objects(&image,objects).await?;
    Ok(image)
}

async fn inspect(path: &Path, m: &RecoveryManifest) -> Result<sessions::Snapshot> {
    let root=tempfile::tempdir()?;
    inspect_into(path, m, root.path()).await
}

#[tokio::test]
async fn proof_backup_covers_accepted_and_unaccepted_raw_payloads() -> Result<()> {
    let root = tempfile::tempdir()?;
    let source = root.path().join("source");
    let pool = crate::pg_fixture::registered(&format!("{}", source.display())).await?;
    let e = Execution::proof_producer(&pool).await?;
    let accepted_bytes = vec![0xfe; 256 * 1024 + 17];
    let (accepted_sha, descriptor) = upload_fixture(&pool, &e, &accepted_bytes).await?;
    let values = BTreeMap::from([("a".to_owned(), descriptor)]);
    let req = CommitOutputs {
        run_id: e.run,
        stage_execution_id: &e.stage,
        agent_execution_id: Some(&e.agent),
        expected_generation: 0,
        idempotency_key: "proof-backup",
        inputs: &[],
        outputs: &values,
    };
    assert_eq!(outputs::commit(&pool, &req).await?, 1);
    let recipient = Recipient::Principal {
        run_id: e.run,
        principal_id: "operator".into(),
    };
    let mut reader = proofs::open(&pool, recipient, 1, "a", &accepted_sha).await?;
    let mut actual = Vec::new();
    while let Some(chunk) = reader.next_chunk().await? {
        actual.extend_from_slice(&chunk);
    }
    assert_eq!(actual, accepted_bytes);
    let draft = Execution::proof_producer(&pool).await?;
    let draft_bytes = b"private unaccepted proof in another run";
    let (draft_sha, _) = upload_fixture(&pool, &draft, draft_bytes).await?;
    let rows: Vec<Option<i64>> = sqlx::query_scalar(
        "SELECT accepted_generation FROM workflow_output_proofs ORDER BY accepted_generation NULLS FIRST",
    )
    .fetch_all(&pool)
    .await?;
    assert_eq!(rows, vec![None, Some(1)]);
    let destination = root.path().join("backup");
    let window = begin_backup(&pool, &destination).await?;
    complete_backup(&pool, &window).await?;
    let manifest: RecoveryManifest =
        serde_json::from_slice(&tokio::fs::read(destination.join("manifest.json")).await?)?;
    let expected = BTreeMap::from([
        (
            format!("workflow-objects/proofs/{accepted_sha}"),
            accepted_sha,
        ),
        (format!("workflow-objects/proofs/{draft_sha}"), draft_sha),
    ]);
    let image=inspect(&destination,&manifest).await?;
    let actual:BTreeMap<_,_>=proof_files::pinned_set(&image)?.into_keys()
        .map(|hash|(format!("workflow-objects/proofs/{hash}"),hash)).collect();
    assert_eq!(
        actual, expected,
        "verified backup omits required accepted/draft raw proof payloads"
    );
    for (relative, hash) in &expected {
        assert_eq!(
            sha256_hex(&tokio::fs::read(destination.join("execution").join(relative)).await?),
            *hash
        );
    }
    pool.close().await;
    Ok(())
}

async fn fixture() -> Result<(tempfile::TempDir, PgPool, Execution)> {
    let root = tempfile::tempdir()?;
    let pool = crate::pg_fixture::registered(&format!(
        "{}",
        root.path().join("source").display()
    ))
    .await?;
    let execution = Execution::proof_producer(&pool).await?;
    Ok((root, pool, execution))
}

async fn accept(pool: &PgPool, execution: &Execution, bytes: &[u8]) -> Result<String> {
    let (hash, descriptor) = upload_fixture(pool, execution, bytes).await?;
    let values = BTreeMap::from([("a".to_owned(), descriptor)]);
    assert_eq!(
        outputs::commit(
            pool,
            &CommitOutputs {
                run_id: execution.run,
                stage_execution_id: &execution.stage,
                agent_execution_id: Some(&execution.agent),
                expected_generation: 0,
                idempotency_key: "accepted-proof",
                inputs: &[],
                outputs: &values
            }
        )
        .await?,
        1
    );
    Ok(hash)
}

async fn backup(pool: &PgPool, path: &Path) -> Result<RecoveryManifest> {
    let window = begin_backup(pool, path).await?;
    complete_backup(pool, &window).await?;
    Ok(serde_json::from_slice(
        &tokio::fs::read(path.join("manifest.json")).await?,
    )?)
}

async fn read_proof(pool: &PgPool, execution: &Execution, hash: &str) -> Result<Vec<u8>> {
    let recipient = Recipient::Principal {
        run_id: execution.run,
        principal_id: "operator".into(),
    };
    let mut reader = proofs::open(pool, recipient, 1, "a", hash).await?;
    let mut bytes = vec![];
    while let Some(chunk) = reader.next_chunk().await? {
        assert!(chunk.len() <= 128 * 1024);
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

async fn proof_root(pool: &PgPool) -> Result<PathBuf> {
    Ok(crate::session_store::connection::objects(pool)?.join("proofs"))
}

#[tokio::test]
async fn cold_snapshot_covers_private_external_draft_without_a_publication() -> Result<()> {
    let (root, pool, execution) = fixture().await?;
    let body = "private response".repeat(1024);
    let hash = sha256_hex(body.as_bytes());
    let values = BTreeMap::from([("a".to_owned(), body.clone()), ("b".to_owned(), body)]);
    outputs::submit(
        &pool,
        &CommitOutputs {
            run_id: execution.run,
            stage_execution_id: &execution.stage,
            agent_execution_id: Some(&execution.agent),
            expected_generation: 0,
            idempotency_key: "draft-only",
            inputs: &[],
            outputs: &values,
        },
    )
    .await?;
    assert_eq!(outputs::current_generation(&pool, execution.run).await?, 0);
    let destination = root.path().join("backup");
    let manifest = backup(&pool, &destination).await?;
    let key = format!("workflow-objects/{hash}");
    let file=destination.join("execution").join(&key);
    assert_eq!(sha256_hex(&tokio::fs::read(&file).await?),hash);
    let image=inspect(&destination,&manifest).await?;
    assert!(image.tables["workflow_output_objects"].iter().any(|o|
        o["sha256"]==hash && o["inline_body"].is_null()));
    let body=tokio::fs::read(&file).await?;
    tokio::fs::remove_file(&file).await?;
    assert!(inspect(&destination,&manifest).await.is_err());
    tokio::fs::write(&file,&body).await?;
    let mut extra=serde_json::to_value(&manifest)?;
    extra["body_files"]=json!({format!("./{key}"):hash.clone()});
    assert!(serde_json::from_value::<RecoveryManifest>(extra).is_err());
    let old_root = proof_root(&pool).await?.parent().unwrap().to_path_buf();
    pool.close().await;
    tokio::fs::rename(old_root, root.path().join("unavailable-original-objects")).await?;
    crate::pg_fixture::with_recovered(&destination.join("execution"), &point(&manifest)?, async |cold| {
        let read=outputs::read_submission(cold,execution.run,&execution.stage,&execution.agent).await?;
        assert_eq!(read.context("missing private response")?.outputs,values);
        Ok(())
    }).await?;
    tokio::fs::write(file,b"truncated").await?;
    assert!(inspect(&destination,&manifest).await.is_err());
    assert!(inspect_into(&destination,&manifest,&root.path().join("damaged")).await.is_err());
    Ok(())
}

#[tokio::test]
async fn cold_snapshot_proof_restore_reads_chunks_and_rechecks_revocation() -> Result<()> {
    use crate::repos::review_source_access::{self, PolicyRule};
    let (root, pool, execution) = fixture().await?;
    let bytes = vec![0x92; 128 * 1024 + 19];
    let hash = accept(&pool, &execution, &bytes).await?;
    let destination = root.path().join("backup");
    let manifest = backup(&pool, &destination).await?;
    let old_proofs = proof_root(&pool).await?;
    pool.close().await;
    tokio::fs::rename(old_proofs, root.path().join("unavailable-original-proofs")).await?;
    crate::pg_fixture::with_recovered(&destination.join("execution"), &point(&manifest)?, async |cold| {
    assert_eq!(read_proof(&cold, &execution, &hash).await?, bytes);
    let recipient = Recipient::Principal {
        run_id: execution.run,
        principal_id: "operator".into(),
    };
    let mut reader = proofs::open(&cold, recipient.clone(), 1, "a", &hash).await?;
    assert!(reader.next_chunk().await?.is_some());
    review_source_access::configure(
        &cold,
        execution.run,
        0,
        &[PolicyRule {
            recipient: recipient.clone(),
            source_name: "a".into(),
            allowed: false,
        }],
    )
    .await?;
    assert!(reader.next_chunk().await.is_err());
    assert!(proofs::open(&cold, recipient, 1, "a", &hash).await.is_err());
        Ok(())
    }).await?;
    Ok(())
}

#[tokio::test]
async fn snapshot_proof_metadata_requires_exact_descriptor_producer_and_length() -> Result<()> {
    let (_root, pool, execution) = fixture().await?;
    let hash = accept(&pool, &execution, b"accepted metadata").await?;
    assert_eq!(proof_files::requirements(&pool).await?.len(), 1);
    sqlx::query("UPDATE workflow_output_proofs SET sha256=$1")
        .bind("a".repeat(64))
        .execute(&pool)
        .await?;
    assert!(proof_files::requirements(&pool).await.is_err());
    sqlx::query("UPDATE workflow_output_proofs SET sha256=$1")
        .bind(&hash)
        .execute(&pool)
        .await?;
    sqlx::query("UPDATE workflow_output_proofs SET byte_length=byte_length+1")
        .execute(&pool)
        .await?;
    assert!(proof_files::requirements(&pool).await.is_err());
    sqlx::query("UPDATE workflow_output_proofs SET byte_length=byte_length-1")
        .execute(&pool)
        .await?;
    sqlx::query("UPDATE workflow_output_generations SET agent_execution_id=NULL")
        .execute(&pool)
        .await?;
    assert!(proof_files::requirements(&pool).await.is_err());
    pool.close().await;
    Ok(())
}

#[tokio::test]
async fn draft_proof_metadata_conflicting_lengths_and_invalid_hash_hold() -> Result<()> {
    let (_root, pool, execution) = fixture().await?;
    let (hash, _) = upload_fixture(&pool, &execution, b"draft one").await?;
    let other = Execution::proof_producer(&pool).await?;
    upload_fixture(&pool, &other, b"draft two longer").await?;
    sqlx::query("UPDATE workflow_output_proofs SET sha256=$1 WHERE run_id=$2")
        .bind(&hash)
        .bind(other.run.to_string())
        .execute(&pool)
        .await?;
    assert!(proof_files::requirements(&pool).await.is_err());
    sqlx::query("UPDATE workflow_output_proofs SET byte_length=9")
        .execute(&pool)
        .await?;
    assert_eq!(proof_files::requirements(&pool).await?.len(), 2);
    sqlx::query("UPDATE workflow_output_proofs SET sha256=$1")
        .bind("A".repeat(64))
        .execute(&pool)
        .await?;
    assert!(proof_files::requirements(&pool).await.is_err());
    pool.close().await;
    Ok(())
}

#[tokio::test]
async fn empty_postgres_backup_retains_an_explicit_empty_proof_table() -> Result<()> {
    let (root, pool, _) = fixture().await?;
    let destination = root.path().join("backup");
    let manifest = backup(&pool, &destination).await?;
    let image=inspect(&destination,&manifest).await?;
    assert_eq!(image.tables["workflow_output_proofs"].len(),0);
    assert!(proof_files::pinned_set(&image)?.is_empty());
    pool.close().await;
    Ok(())
}

#[tokio::test]
async fn proof_manifest_requires_exact_keys_and_component_membership() -> Result<()> {
    let (root, pool, execution) = fixture().await?;
    let hash = accept(&pool, &execution, b"exact backup membership").await?;
    let destination = root.path().join("backup");
    let manifest = backup(&pool, &destination).await?;
    let key = format!("workflow-objects/proofs/{hash}");
    let image=inspect(&destination,&manifest).await?;
    let pinned=proof_files::pinned_set(&image)?;
    assert_eq!(pinned.len(),1);
    assert_eq!(pinned[&hash],b"exact backup membership".len() as u64);
    let path=destination.join("execution").join(manifest.seal.sha256());
    let bytes=tokio::fs::read(&path).await?;
    let record:Value=serde_json::from_slice(&bytes)?;
    let mut missing=record.clone();
    missing["image"]["execution"]["tables"].as_object_mut().unwrap().remove("workflow_output_proofs");
    let mut renamed=record.clone();
    renamed["image"]["execution"]["tables"]["workflow_output_proofs"][0]["sha256"]=json!(format!("./{key}"));
    let mut extra=record.clone();
    let rows=extra["image"]["execution"]["tables"]["workflow_output_proofs"].as_array_mut().unwrap();
    rows.push(rows[0].clone());
    for bad in [missing,renamed,extra] {
        tokio::fs::write(&path,serde_json::to_vec(&bad)?).await?;
        assert!(inspect(&destination,&manifest).await.is_err());
    }
    tokio::fs::write(&path,bytes).await?;
    let mut changed=serde_json::to_value(&manifest)?;
    changed["witness"]["execution_sha256"]=json!("a".repeat(64));
    let wrong:RecoveryManifest=serde_json::from_value(changed)?;
    assert!(inspect(&destination,&wrong).await.is_err());
    inspect(&destination,&manifest).await?;
    pool.close().await;
    Ok(())
}

#[tokio::test]
async fn proof_raw_integrity_rejects_missing_corrupt_short_and_long_payloads() -> Result<()> {
    let (root, pool, execution) = fixture().await?;
    let bytes = b"bounded exact raw object";
    let hash = accept(&pool, &execution, bytes).await?;
    let destination = root.path().join("backup");
    let manifest = backup(&pool, &destination).await?;
    let file = destination.join(format!("execution/workflow-objects/proofs/{hash}"));
    for damaged in [
        vec![0; bytes.len()],
        bytes[..bytes.len() - 1].to_vec(),
        [bytes.as_slice(), b"extra"].concat(),
    ] {
        tokio::fs::write(&file, damaged).await?;
        assert!(
            inspect(&destination,&manifest)
                .await
                .is_err()
        );
    }
    tokio::fs::remove_file(&file).await?;
    assert!(
        inspect(&destination,&manifest)
            .await
            .is_err()
    );
    tokio::fs::write(&file, bytes).await?;
    inspect(&destination,&manifest).await?;
    pool.close().await;
    Ok(())
}

#[tokio::test]
async fn proof_files_reject_fifo_symlinks_and_parent_redirection_without_blocking() -> Result<()> {
    use std::{
        ffi::CString,
        os::unix::{ffi::OsStrExt, fs::symlink},
    };
    let (root, pool, execution) = fixture().await?;
    let bytes = b"do not follow proof links";
    let hash = accept(&pool, &execution, bytes).await?;
    let destination = root.path().join("backup");
    let manifest = backup(&pool, &destination).await?;
    let directory = destination.join("execution/workflow-objects/proofs");
    let file = directory.join(&hash);
    let outside = root.path().join("outside");
    tokio::fs::write(&outside, bytes).await?;
    tokio::fs::remove_file(&file).await?;
    symlink(&outside, &file)?;
    assert!(
        inspect(&destination,&manifest)
            .await
            .is_err()
    );
    tokio::fs::remove_file(&file).await?;
    let fifo = CString::new(file.as_os_str().as_bytes())?;
    assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
    assert!(tokio::time::timeout(
        Duration::from_secs(2),
        inspect(&destination,&manifest)
    )
    .await?
    .is_err());
    tokio::fs::remove_file(&file).await?;
    tokio::fs::write(&file, bytes).await?;
    let saved = destination.join("saved-proofs");
    tokio::fs::rename(&directory, &saved).await?;
    symlink(&saved, &directory)?;
    assert!(
        inspect(&destination,&manifest)
            .await
            .is_err()
    );
    tokio::fs::remove_file(&directory).await?;
    tokio::fs::rename(saved, &directory).await?;
    let evil_legacy = root.path().join("redirected-objects");
    tokio::fs::create_dir(&evil_legacy).await?;
    symlink(&directory, evil_legacy.join("proofs"))?;
    assert!(
        inspect_into(&destination,&manifest,&evil_legacy)
            .await
            .is_err()
    );
    assert_eq!(tokio::fs::read(outside).await?, bytes);
    pool.close().await;
    Ok(())
}

#[tokio::test]
async fn missing_proof_backup_preserves_last_verified_and_retry_is_safe() -> Result<()> {
    let (root, pool, execution) = fixture().await?;
    let bytes = b"last verified proof";
    let hash = accept(&pool, &execution, bytes).await?;
    backup(&pool, &root.path().join("good")).await?;
    let good: String =
        sqlx::query_scalar("SELECT backup_id FROM review_storage_last_verified_backup")
            .fetch_one(&pool)
            .await?;
    tokio::fs::remove_file(proof_root(&pool).await?.join(&hash)).await?;
    let window = begin_backup(&pool, &root.path().join("incomplete")).await?;
    assert!(complete_backup(&pool, &window).await.is_err());
    let after: String =
        sqlx::query_scalar("SELECT backup_id FROM review_storage_last_verified_backup")
            .fetch_one(&pool)
            .await?;
    assert_eq!(after, good);
    assert!(!root.path().join("incomplete/last_verified_backup").exists());
    tokio::fs::write(proof_root(&pool).await?.join(&hash), bytes).await?;
    backup(&pool, &root.path().join("retry")).await?;
    pool.close().await;
    Ok(())
}

async fn archived_candidate(
    pool: &PgPool,
    execution: &Execution,
) -> Result<(i64, PathBuf, CapturedCandidate)> {
    let (event,path): (i64,String) = sqlx::query_as("SELECT a.event_id,r.archive_path FROM review_storage_acceptances a JOIN public.review_storage_event_archives r USING(event_id)
        WHERE r.store_id=current_setting('chainworks.store_id') AND a.run_id=$1 AND a.generation=1")
        .bind(execution.run.to_string()).fetch_one(pool).await?;
    let path = PathBuf::from(path);
    let candidate = serde_json::from_slice(&tokio::fs::read(&path).await?)?;
    Ok((event, path, candidate))
}

#[tokio::test]
async fn proof_only_b_archive_restores_from_sidecar_without_original_raw_source() -> Result<()> {
    let (root, pool, execution) = fixture().await?;
    let destination = crate::pg_fixture::backup_destination(&pool).await?;
    let manifest = backup(&pool, &destination).await?;
    let bytes = vec![0x73; 128 * 1024 + 3];
    let hash = accept(&pool, &execution, &bytes).await?;
    let event: i64 =
        sqlx::query_scalar("SELECT event_id FROM review_storage_acceptances WHERE run_id=$1")
            .bind(execution.run.to_string())
            .fetch_one(&pool)
            .await?;
    assert!(event > manifest.frontier);
    archive_event(&pool, event, &crate::pg_fixture::archive_destination(&pool).await?).await?;
    let (_, path, candidate) = archived_candidate(&pool, &execution).await?;
    assert_eq!(candidate.proofs.len(), 1);
    assert!(
        candidate.outputs.is_empty(),
        "this must exercise the non-review-only branch"
    );
    let original = proof_root(&pool).await?;
    tokio::fs::rename(&original, root.path().join("unavailable-live-raw")).await?;
    assert!(read_proof(&pool, &execution, &hash).await.is_err());
    // Lose the original raw payload after A. Only B's verified event
    // sidecar can supply these bytes to the fenced repair.
    assert!(crate::pg_fixture::repair(&pool,&destination).await?.is_empty());
    assert_eq!(read_proof(&pool, &execution, &hash).await?, bytes);
    assert!(path.exists());
    pool.close().await;
    Ok(())
}

#[tokio::test]
async fn b_proof_archive_missing_refs_metadata_corruption_and_wrong_identity_hold() -> Result<()> {
    let (root, pool, execution) = fixture().await?;
    let hash = accept(&pool, &execution, b"archive B required bytes").await?;
    let event: i64 =
        sqlx::query_scalar("SELECT event_id FROM review_storage_acceptances WHERE run_id=$1")
            .bind(execution.run.to_string())
            .fetch_one(&pool)
            .await?;
    archive_event(&pool, event, &crate::pg_fixture::archive_destination(&pool).await?).await?;
    let (_, path, candidate) = archived_candidate(&pool, &execution).await?;
    let mut omitted = candidate.clone();
    omitted.proofs.clear();
    assert!(proof_files::restore_archive(&pool, &path, 1, &omitted)
        .await
        .is_err());
    let mut changed = serde_json::to_value(&candidate)?;
    changed["proofs"][0]["agent_execution_id"] = json!("another-producer");
    let wrong: CapturedCandidate = serde_json::from_value(changed)?;
    assert!(proof_files::restore_archive(&pool, &path, 1, &wrong)
        .await
        .is_err());
    assert!(proof_files::restore_archive(&pool, &path, 2, &candidate)
        .await
        .is_err());
    let raw = path
        .with_file_name(format!(
            "{}.proofs",
            path.file_name().unwrap().to_string_lossy()
        ))
        .join(&hash);
    let bytes = tokio::fs::read(&raw).await?;
    tokio::fs::write(&raw, vec![0; bytes.len()]).await?;
    assert!(
        proof_files::restore_archive(&pool, &path, 1, &candidate)
            .await
            .is_err(),
        "live raw bytes must not substitute for archive corruption"
    );
    tokio::fs::remove_file(&raw).await?;
    assert!(proof_files::restore_archive(&pool, &path, 1, &candidate)
        .await
        .is_err());
    tokio::fs::write(&raw, bytes).await?;
    sqlx::query("DELETE FROM workflow_output_proofs WHERE run_id=$1")
        .bind(execution.run.to_string())
        .execute(&pool)
        .await?;
    assert!(
        proof_files::restore_archive(&pool, &path, 1, &candidate)
            .await
            .is_err(),
        "omitted live metadata must not pass as a legacy archive"
    );
    pool.close().await;
    Ok(())
}

// Preserve the original pointer and exact private path while simulating
// loss of the complete archive directory, including the proof sidecars.
async fn prior_archive(pool: &PgPool, event: i64, prior: &Path) -> Result<()> {
    let destination = crate::pg_fixture::archive_destination(pool).await?;
    archive_event(pool, event, &destination).await?;
    anyhow::ensure!(destination.canonicalize()?.starts_with(prior.parent().unwrap().canonicalize()?));
    tokio::fs::rename(&destination, prior).await?;
    Ok(())
}

#[tokio::test]
async fn failed_b_archive_keeps_prior_pointer_and_legacy_serialization_bytes() -> Result<()> {
    let legacy = br#"{"candidate_id":"c","run_id":"r","request_hash":"q","manifest_hash":"m","manifest_json":"{}","created_at":1,"outputs":[],"decisions":[]}"#;
    let candidate: CapturedCandidate = serde_json::from_slice(legacy)?;
    assert!(candidate.proofs.is_empty());
    assert_eq!(serde_json::to_vec(&candidate)?, legacy);
    let (root, pool, execution) = fixture().await?;
    let hash = accept(&pool, &execution, b"archive durable pointer").await?;
    let event: i64 =
        sqlx::query_scalar("SELECT event_id FROM review_storage_acceptances WHERE run_id=$1")
            .bind(execution.run.to_string())
            .fetch_one(&pool)
            .await?;
    prior_archive(&pool, event, &root.path().join("good-archive")).await?;
    let before: (String, String) = sqlx::query_as(
        "SELECT archive_path,manifest_hash FROM public.review_storage_event_archives
         WHERE store_id=current_setting('chainworks.store_id') AND event_id=$1",
    )
    .bind(event)
    .fetch_one(&pool)
    .await?;
    tokio::fs::remove_file(proof_root(&pool).await?.join(&hash)).await?;
    let destination = crate::pg_fixture::archive_destination(&pool).await?;
    assert!(
        archive_event(&pool, event, &destination)
            .await
            .is_err()
    );
    let after: (String, String) = sqlx::query_as(
        "SELECT archive_path,manifest_hash FROM public.review_storage_event_archives
         WHERE store_id=current_setting('chainworks.store_id') AND event_id=$1",
    )
    .bind(event)
    .fetch_one(&pool)
    .await?;
    assert_eq!(after, before);
    assert!(!destination
        .join(Path::new(&before.0).file_name().unwrap())
        .exists());
    pool.close().await;
    Ok(())
}

#[tokio::test]
async fn cancelled_proof_backup_retains_existing_lock_until_physical_copy_finishes() -> Result<()> {
    let (root, pool, execution) = fixture().await?;
    let bytes = b"physical backup ownership";
    let hash = accept(&pool, &execution, bytes).await?;
    backup(&pool, &root.path().join("good")).await?;
    let prior: String =
        sqlx::query_scalar("SELECT backup_id FROM review_storage_last_verified_backup")
            .fetch_one(&pool)
            .await?;
    let destination = root.path().join("paused-backup");
    let window = begin_backup(&pool, &destination).await?;
    let pause = proof_files::copy_test::on(destination.join("execution/workflow-objects/proofs"));
    let task_pool = pool.clone();
    let task_window = window.clone();
    let task = tokio::spawn(async move { complete_backup(&task_pool, &task_window).await });
    tokio::time::timeout(Duration::from_secs(10), pause.entered()).await?;
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
    let lock = format!("backup-{}", window.backup_id);
    assert_eq!(
        super::super::cleanup::lifecycle_lock(&pool, &lock)
            .await
            .unwrap_err()
            .to_string(),
        "review_storage_lifecycle_busy"
    );
    let retained: String =
        sqlx::query_scalar("SELECT backup_id FROM review_storage_last_verified_backup")
            .fetch_one(&pool)
            .await?;
    assert_eq!(retained, prior);
    assert!(!destination.join("manifest.json").exists());
    pause.release();
    // ACK is emitted after the blocking closure drops its open files and its
    // clone of the actual pre-existing backup lifecycle lock.
    tokio::time::timeout(Duration::from_secs(10), pause.finished()).await?;
    drop(super::super::cleanup::lifecycle_lock(&pool, &lock).await?);
    cancel_backup(&pool, &window.backup_id).await?;
    let retry = root.path().join("retry-backup");
    backup(&pool, &retry).await?;
    assert_eq!(
        tokio::fs::read(retry.join(format!("execution/workflow-objects/proofs/{hash}"))).await?,
        bytes
    );
    pool.close().await;
    Ok(())
}

#[tokio::test]
async fn cancelled_b_archive_drains_physical_copy_before_retry_and_keeps_held_route() -> Result<()>
{
    let (root, pool, execution) = fixture().await?;
    let bytes = b"physical archive ownership";
    let hash = accept(&pool, &execution, bytes).await?;
    let event: i64 =
        sqlx::query_scalar("SELECT event_id FROM review_storage_acceptances WHERE run_id=$1")
            .bind(execution.run.to_string())
            .fetch_one(&pool)
            .await?;
    prior_archive(&pool, event, &root.path().join("good-archive")).await?;
    let prior: (String, String) = sqlx::query_as(
        "SELECT archive_path,manifest_hash FROM public.review_storage_event_archives
         WHERE store_id=current_setting('chainworks.store_id') AND event_id=$1",
    )
    .bind(event)
    .fetch_one(&pool)
    .await?;
    sqlx::query(
        "UPDATE review_storage_routes SET backend='postgresql_v1',state='held' WHERE run_id=$1",
    )
    .bind(execution.run.to_string())
    .execute(&pool)
    .await?;
    let destination = crate::pg_fixture::archive_destination(&pool).await?;
    let name = Path::new(&prior.0).file_name().unwrap().to_string_lossy();
    let pause = proof_files::copy_test::on(destination.join(format!("{name}.proofs")));
    let task_pool = pool.clone();
    let task_destination = destination.clone();
    let task =
        tokio::spawn(async move { archive_event(&task_pool, event, &task_destination).await });
    tokio::time::timeout(Duration::from_secs(10), pause.entered()).await?;
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
    assert_eq!(
        proof_files::owner(&pool, &format!("archive-{event}"), &destination)
            .await
            .unwrap_err()
            .to_string(),
        "review_storage_lifecycle_busy"
    );
    let retained: (String, String) = sqlx::query_as(
        "SELECT archive_path,manifest_hash FROM public.review_storage_event_archives
         WHERE store_id=current_setting('chainworks.store_id') AND event_id=$1",
    )
    .bind(event)
    .fetch_one(&pool)
    .await?;
    assert_eq!(retained, prior);
    assert_eq!(
        super::super::route(&pool, execution.run).await?.state,
        "held"
    );
    assert!(!destination.join(name.as_ref()).exists());
    pause.release();
    tokio::time::timeout(Duration::from_secs(10), pause.finished()).await?;
    drop(proof_files::owner(&pool, &format!("archive-{event}"), &destination).await?);
    archive_event(&pool, event, &destination).await?;
    assert_eq!(
        super::super::route(&pool, execution.run).await?.state,
        "held"
    );
    let (_, path, candidate) = archived_candidate(&pool, &execution).await?;
    assert_eq!(path.parent(), Some(destination.as_path()));
    tokio::fs::remove_file(proof_root(&pool).await?.join(&hash)).await?;
    proof_files::restore_archive(&pool, &path, 1, &candidate).await?;
    assert_eq!(read_proof(&pool, &execution, &hash).await?, bytes);
    pool.close().await;
    Ok(())
}

#[tokio::test]
#[ignore = "requires explicit isolated PostgreSQL fixture"]
async fn postgres_mixed_b_archive_recovers_actual_pg_rows_and_raw_proof_loss() -> Result<()> {
    let (root, pool, execution) = fixture().await?;
    let pg=crate::session_store::get(&pool).unwrap().pg.clone();
    crate::pg_fixture::require_route(&pool, execution.run, 1, "postgresql_v1").await?;
    let destination = crate::pg_fixture::backup_destination(&pool).await?;
    let manifest = backup(&pool, &destination).await?;
    sqlx::query("UPDATE work_items SET payload_json=(payload_json::jsonb||jsonb_build_object('task_outputs',json_build_array('a','proposal_review_binary')))::text WHERE id=$1")
        .bind(&execution.agent).execute(&pool).await?;
    let bytes = vec![0x4e; 128 * 1024 + 29];
    let (hash, descriptor) = upload_fixture(&pool, &execution, &bytes).await?;
    let review = "exact historical mixed review body ".repeat(12);
    let values = BTreeMap::from([
        ("a".to_owned(), descriptor),
        ("proposal_review_binary".to_owned(), review.clone()),
    ]);
    assert_eq!(
        outputs::commit(
            &pool,
            &CommitOutputs {
                run_id: execution.run,
                stage_execution_id: &execution.stage,
                agent_execution_id: Some(&execution.agent),
                expected_generation: 0,
                idempotency_key: "mixed-b-proof",
                inputs: &[],
                outputs: &values
            }
        )
        .await?,
        1
    );
    let event: i64 =
        sqlx::query_scalar("SELECT event_id FROM review_storage_acceptances WHERE run_id=$1")
            .bind(execution.run.to_string())
            .fetch_one(&pool)
            .await?;
    assert!(event > manifest.frontier);
    let candidates: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM review_storage_candidates WHERE run_id=$1")
            .bind(execution.run.to_string())
            .fetch_one(&pg)
            .await?;
    let bodies: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM review_storage_outputs o JOIN review_storage_candidates c USING(candidate_id) WHERE c.run_id=$1")
        .bind(execution.run.to_string()).fetch_one(&pg).await?;
    assert_eq!(
        (candidates, bodies),
        (1, 1),
        "physical PG loss requires existing candidate and body rows"
    );
    archive_event(&pool, event, &crate::pg_fixture::archive_destination(&pool).await?).await?;
    assert_eq!(read_proof(&pool, &execution, &hash).await?, bytes);
    tokio::fs::remove_file(proof_root(&pool).await?.join(&hash)).await?;
    assert!(read_proof(&pool, &execution, &hash).await.is_err());
    let removed_bodies = sqlx::query("DELETE FROM review_storage_outputs WHERE candidate_id IN (SELECT candidate_id FROM review_storage_candidates WHERE run_id=$1)")
        .bind(execution.run.to_string()).execute(&pg).await?.rows_affected();
    let removed_candidates = sqlx::query("DELETE FROM review_storage_candidates WHERE run_id=$1")
        .bind(execution.run.to_string())
        .execute(&pg)
        .await?
        .rows_affected();
    assert_eq!((removed_candidates, removed_bodies), (1, 1));
    let live_b: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM workflow_output_proofs WHERE run_id=$1 AND accepted_generation=1",
    )
    .bind(execution.run.to_string())
    .fetch_one(&pool)
    .await?;
    assert_eq!(live_b, 1, "authoritative acceptance B must remain intact");
    assert!(crate::pg_fixture::repair(&pool,&destination)
        .await?
        .is_empty());
    assert_eq!(
        super::super::route(&pool, execution.run).await?.state,
        "active"
    );
    let restored = outputs::read_at(&pool, execution.run, "proposal_review_binary", 1)
        .await?
        .ok_or(StorageError::Missing)?;
    assert_eq!((restored.generation, restored.content), (1, review.clone()));
    let pg_bytes: Vec<u8> = sqlx::query_scalar("SELECT o.body FROM review_storage_outputs o JOIN review_storage_candidates c USING(candidate_id) WHERE c.run_id=$1 AND o.name='proposal_review_binary'")
        .bind(execution.run.to_string()).fetch_one(&pg).await?;
    assert_eq!(pg_bytes, review.as_bytes());
    assert_eq!(read_proof(&pool, &execution, &hash).await?, bytes);
    pool.close().await;
    Ok(())
}

#[tokio::test]
#[ignore = "requires explicit isolated PostgreSQL fixture"]
async fn postgres_proof_only_b_archive_restores_before_activation_and_missing_blob_holds(
) -> Result<()> {
    let (root, pool, execution) = fixture().await?;
    let pg=crate::session_store::get(&pool).unwrap().pg.clone();
    crate::pg_fixture::require_route(&pool, execution.run, 1, "postgresql_v1").await?;
    let destination = crate::pg_fixture::backup_destination(&pool).await?;
    backup(&pool, &destination).await?;
    let bytes = b"public PG recovery retains exact acceptance B";
    let hash = accept(&pool, &execution, bytes).await?;
    let event: i64 =
        sqlx::query_scalar("SELECT event_id FROM review_storage_acceptances WHERE run_id=$1")
            .bind(execution.run.to_string())
            .fetch_one(&pool)
            .await?;
    archive_event(&pool, event, &crate::pg_fixture::archive_destination(&pool).await?).await?;
    let (_, path, _) = archived_candidate(&pool, &execution).await?;
    tokio::fs::remove_file(proof_root(&pool).await?.join(&hash)).await?;
    sqlx::query("DELETE FROM review_storage_candidates WHERE run_id=$1")
        .bind(execution.run.to_string())
        .execute(&pg)
        .await?;
    assert!(crate::pg_fixture::repair(&pool,&destination)
        .await?
        .is_empty());
    assert_eq!(
        super::super::route(&pool, execution.run).await?.state,
        "active"
    );
    assert_eq!(read_proof(&pool, &execution, &hash).await?, bytes);
    let raw = path
        .with_file_name(format!(
            "{}.proofs",
            path.file_name().unwrap().to_string_lossy()
        ))
        .join(&hash);
    tokio::fs::remove_file(raw).await?;
    tokio::fs::remove_file(proof_root(&pool).await?.join(&hash)).await?;
    assert_eq!(
        crate::pg_fixture::repair(&pool,&destination).await?,
        vec![(execution.run.to_string(), 1)]
    );
    assert_eq!(
        super::super::route(&pool, execution.run).await?.state,
        "held"
    );
    pool.close().await;
    Ok(())
}
