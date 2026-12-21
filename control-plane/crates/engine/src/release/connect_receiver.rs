//! Bounded sandbox delivery to an independently observable loopback receiver.
//! No proxy, redirects, credentials or arbitrary host resolution are involved.
use super::connect::{ConnectUploadReceipt, ReleaseBundleManifest};
use anyhow::{ensure, Context, Result};
use chrono::Utc;
use domain::run::DeliveryConfiguration;
use sha2::{Digest, Sha256};
use std::path::Path;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const MAX_RESPONSE: u64 = 64 * 1024;

pub(super) fn endpoint(config: &DeliveryConfiguration) -> Result<(u16, &str, &str)> {
    ensure!(
        config.release_mode.as_deref() == Some("sandbox"),
        "verified_receiver_unavailable: configured release mode has no verified upload adapter"
    );
    let target = config
        .release_target_id
        .as_deref()
        .context("missing release target")?;
    let tail = target
        .strip_prefix("http://127.0.0.1:")
        .context("verified_receiver_unavailable: sandbox requires an explicit loopback receiver")?;
    let (port, path) = tail.split_once('/').context("invalid sandbox receiver")?;
    let port: u16 = port.parse().context("invalid sandbox receiver port")?;
    ensure!(
        port != 0
            && !path.is_empty()
            && path
                .bytes()
                .all(|c| c.is_ascii_graphic() && !matches!(c, b'#' | b'?' | b'\\')),
        "invalid sandbox receiver path"
    );
    Ok((port, path, target))
}

async fn digest(file: &mut tokio::fs::File) -> Result<(String, u64)> {
    ensure!(
        file.metadata().await?.is_file(),
        "upload artifact must be a regular file"
    );
    let mut hash = Sha256::new();
    let mut size = 0u64;
    let mut chunk = vec![0; 64 * 1024];
    loop {
        let count = file.read(&mut chunk).await?;
        if count == 0 {
            break;
        }
        hash.update(&chunk[..count]);
        size = size
            .checked_add(count as u64)
            .context("upload length overflow")?;
    }
    Ok((format!("{:x}", hash.finalize()), size))
}

pub(crate) struct PreparedUpload {
    source: tokio::fs::File,
    stream: tokio::net::TcpStream,
    target: String,
    key: String,
    hash: String,
    length: u64,
    header: String,
}

pub(super) async fn upload(
    bundle: &ReleaseBundleManifest,
    config: &DeliveryConfiguration,
    key: &str,
) -> Result<ConnectUploadReceipt> {
    prepare(bundle, config, key).await?.send().await
}

pub(crate) async fn prepare(
    bundle: &ReleaseBundleManifest,
    config: &DeliveryConfiguration,
    key: &str,
) -> Result<PreparedUpload> {
    tokio::time::timeout(
        std::time::Duration::from_secs(30),
        prepare_inner(bundle, config, key),
    )
    .await
    .context("upload preflight deadline expired")?
}

async fn prepare_inner(
    bundle: &ReleaseBundleManifest,
    config: &DeliveryConfiguration,
    key: &str,
) -> Result<PreparedUpload> {
    let (port, path, target) = endpoint(config)?;
    ensure!(
        !key.is_empty()
            && key.len() <= 256
            && key
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b':')),
        "invalid upload idempotency key"
    );
    let file = Path::new(bundle.archive_path.as_deref().context("archive_missing")?);
    let mut source = tokio::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(file)
        .await?;
    let (hash, length) = digest(&mut source).await?;
    ensure!(
        hash == bundle.checksum_sha256 && length == u64::try_from(bundle.size_bytes)?,
        "upload artifact integrity mismatch"
    );
    tokio::io::AsyncSeekExt::rewind(&mut source).await?;
    let stream = tokio::net::TcpStream::connect((std::net::Ipv4Addr::LOCALHOST, port))
        .await
        .context("connect receiver unavailable")?;
    let header=format!("POST /{path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: application/octet-stream\r\nContent-Length: {length}\r\nIdempotency-Key: {key}\r\nX-Content-SHA256: {hash}\r\nConnection: close\r\n\r\n");
    Ok(PreparedUpload {
        source,
        stream,
        target: target.into(),
        key: key.into(),
        hash,
        length,
        header,
    })
}

impl PreparedUpload {
    pub(crate) async fn send(self) -> Result<ConnectUploadReceipt> {
        tokio::time::timeout(std::time::Duration::from_secs(30), self.send_inner())
            .await
            .context("connect_receiver_outcome_unknown: deadline expired")?
    }

    async fn send_inner(self) -> Result<ConnectUploadReceipt> {
        let Self {
            mut source,
            mut stream,
            target,
            key,
            hash,
            length,
            header,
        } = self;
        stream.write_all(header.as_bytes()).await?;
        let mut hash_sent = Sha256::new();
        let mut sent = 0u64;
        let mut chunk = vec![0; 64 * 1024];
        loop {
            let count = source.read(&mut chunk).await?;
            if count == 0 {
                break;
            }
            sent = sent
                .checked_add(count as u64)
                .context("upload length overflow")?;
            ensure!(sent <= length, "upload artifact changed during dispatch");
            hash_sent.update(&chunk[..count]);
            stream.write_all(&chunk[..count]).await?;
        }
        ensure!(
            sent == length && format!("{:x}", hash_sent.finalize()) == hash,
            "upload artifact changed during dispatch"
        );
        acknowledgement(stream, &target, &key, &hash, length).await
    }
}

pub(super) async fn lookup(
    config: &DeliveryConfiguration,
    key: &str,
    hash: &str,
    length: u64,
) -> Result<ConnectUploadReceipt> {
    let (port, path, target) = endpoint(config)?;
    anyhow::ensure!(
        key.starts_with("forge-release-v1:")
            && key
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b':')),
        "invalid original effect key"
    );
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        let mut stream = tokio::net::TcpStream::connect((std::net::Ipv4Addr::LOCALHOST,port)).await?;
        stream.write_all(format!("GET /{path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nIdempotency-Key: {key}\r\nConnection: close\r\n\r\n").as_bytes()).await?;
        acknowledgement(stream,target,key,hash,length).await
    }).await?
}

async fn acknowledgement(
    mut stream: tokio::net::TcpStream,
    target: &str,
    key: &str,
    hash: &str,
    length: u64,
) -> Result<ConnectUploadReceipt> {
    let mut response = Vec::new();
    (&mut stream)
        .take(MAX_RESPONSE + 1)
        .read_to_end(&mut response)
        .await
        .context("connect_receiver_outcome_unknown: acknowledgement unavailable")?;
    ensure!(
        response.len() as u64 <= MAX_RESPONSE,
        "connect_receiver_outcome_unknown: oversized acknowledgement"
    );
    let boundary = response
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .context("connect_receiver_outcome_unknown: malformed acknowledgement")?;
    let headers =
        std::str::from_utf8(&response[..boundary]).context("invalid receiver response headers")?;
    let status = headers.lines().next().unwrap_or("");
    ensure!(
        matches!(
            status
                .split_ascii_whitespace()
                .take(2)
                .collect::<Vec<_>>()
                .as_slice(),
            ["HTTP/1.1" | "HTTP/1.0", "200" | "201"]
        ),
        "connect_receiver_outcome_unknown: receiver did not acknowledge acceptance"
    );
    let body = &response[boundary + 4..];
    let mut lengths = headers.lines().skip(1).filter_map(|line| {
        line.split_once(':')
            .filter(|(k, _)| k.eq_ignore_ascii_case("content-length"))
            .map(|(_, v)| v.trim().parse::<usize>())
    });
    let declared = lengths
        .next()
        .context("acknowledgement content length missing")??;
    ensure!(
        lengths.next().is_none()
            && declared == body.len()
            && !headers.lines().any(|line| line
                .split_once(':')
                .is_some_and(|(k, _)| k.eq_ignore_ascii_case("transfer-encoding"))),
        "connect_receiver_outcome_unknown: invalid acknowledgement framing"
    );
    let acknowledgement: serde_json::Value = serde_json::from_slice(body)
        .context("connect_receiver_outcome_unknown: invalid acknowledgement")?;
    ensure!(
        acknowledgement["status"] == "accepted"
            && acknowledgement["sha256"] == hash
            && acknowledgement["byte_length"].as_u64() == Some(length)
            && acknowledgement["idempotency_key"] == key,
        "connect_receiver_outcome_unknown: acknowledgement does not match dispatched bytes"
    );
    let id = acknowledgement["upload_id"]
        .as_str()
        .filter(|s| !s.is_empty() && s.len() <= 256 && s.chars().all(|c| !c.is_control()))
        .context("receiver upload identity missing")?;
    Ok(ConnectUploadReceipt {
        artifact_id: id.into(),
        destination: target.into(),
        release_target_id: target.into(),
        release_mode: "sandbox".into(),
        status: "success".into(),
        failure_reason: None,
        timestamp: Utc::now(),
    })
}
