use super::*;
use crate::repos::human_files::release_tests::{after_snapshot, stale, Fixture};

async fn published() -> Result<(Fixture, Vec<u8>, String)> {
    let f = Fixture::new().await?;
    let bytes = vec![0xfe; CHUNK * 2 + 1];
    let digest = sha256_hex(&bytes);
    let request = Upload {
        run_id: f.run,
        stage: &f.stage,
        execution: &f.agent,
        base: 0,
        name: "a",
        proof: Proof {
            sha256: digest.clone(),
            byte_length: bytes.len() as u64,
        },
    };
    let value = upload(
        &f.pool,
        &request,
        futures_util::stream::iter([Ok::<_, ()>(&bytes)]),
        || true,
    )
    .await?;
    let data = BTreeMap::from([("a".into(), value), ("b".into(), "companion".into())]);
    ensure!(super::super::commit(&f.pool, &f.request(&data)).await? == 1);
    Ok((f, bytes, digest))
}

#[tokio::test]
async fn proof_open_rechecks_receipt_after_full_digest_before_metadata() -> Result<()> {
    let (f, bytes, digest) = published().await?;
    let pool = f.pool.clone();
    let recipient = f.recipient.clone();
    let old_digest = digest.clone();
    let old = after_snapshot(
        "proof-open",
        async move { open(&pool, recipient, 1, "a", &old_digest).await },
        f.policy(0, true),
    )
    .await;
    stale(old)?;
    let mut fresh = open(&f.pool, f.recipient.clone(), 1, "a", &digest).await?;
    assert_eq!(fresh.length(), bytes.len());
    assert_eq!(fresh.next_chunk().await?.unwrap(), bytes[..CHUNK]);
    Ok(())
}

#[tokio::test]
async fn proof_stream_retains_original_receipt_for_first_and_later_chunks() -> Result<()> {
    let (f, bytes, digest) = published().await?;
    let mut first = open(&f.pool, f.recipient.clone(), 1, "a", &digest).await?;
    let mut later = open(&f.pool, f.recipient.clone(), 1, "a", &digest).await?;
    assert_eq!(later.next_chunk().await?.unwrap(), bytes[..CHUNK]);
    f.policy(0, true).await?;
    let first_result = first.next_chunk().await;
    let later_result = later.next_chunk().await;
    stale(first_result)?;
    stale(later_result)?;
    let mut fresh = open(&f.pool, f.recipient.clone(), 1, "a", &digest).await?;
    assert_eq!(fresh.next_chunk().await?.unwrap(), bytes[..CHUNK]);
    f.policy(1, false).await?;
    let denied = open(&f.pool, f.recipient.clone(), 1, "a", &digest).await;
    assert!(matches!(
        denied
            .err()
            .and_then(|e| e.downcast::<access::AccessError>().ok()),
        Some(access::AccessError::NotFound)
    ));
    Ok(())
}
