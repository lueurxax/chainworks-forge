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
