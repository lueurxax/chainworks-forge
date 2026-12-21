use super::{identity, protocol, FRAME_LIMIT, IDLE};
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::{
    io::Read,
    os::{
        fd::AsFd,
        unix::fs::{MetadataExt, OpenOptionsExt},
    },
    path::{Path, PathBuf},
};
use tokio::{
    io::{AsyncBufRead, AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::UnixStream,
    time::timeout,
};

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ClientConfig {
    pub schema: String,
    pub scope_id: String,
    pub controller_epoch: uuid::Uuid,
    pub socket_path: PathBuf,
    pub controller_pid: u32,
    pub controller_uid: u32,
    pub controller_start_seconds: u64,
    pub controller_start_micros: u64,
    pub controller_audit_token: [u32; 8],
}

impl ClientConfig {
    pub(super) fn read(path: &Path) -> Result<Self> {
        let control = path.parent().context("source_config_invalid")?;
        let root = control.parent().context("source_config_invalid")?;
        let leaf = root
            .file_name()
            .and_then(|s| s.to_str())
            .context("source_config_invalid")?;
        ensure!(
            leaf.strip_prefix("cws-").is_some_and(|id| id.len() == 32
                && id
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)))
                && path.as_os_str()
                    == Path::new("/private/tmp")
                        .join(leaf)
                        .join("control/broker.json")
                        .as_os_str(),
            "source_config_invalid"
        );
        let file = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW)
            .open(path)?;
        let metadata = file.metadata()?;
        ensure!(
            metadata.is_file()
                && metadata.uid() == unsafe { libc::geteuid() }
                && metadata.nlink() == 1
                && metadata.mode() & 0o222 == 0
                && metadata.len() <= 16 * 1024,
            "source_config_invalid"
        );
        let mut bytes = Vec::new();
        file.take(16 * 1024 + 1).read_to_end(&mut bytes)?;
        ensure!(bytes.len() <= 16 * 1024, "source_config_invalid");
        let config: Self =
            serde_json::from_slice(&bytes).map_err(|_| anyhow::anyhow!("source_config_invalid"))?;
        ensure!(
            config.schema == "execution_source_broker_v1"
                && config.controller_audit_token[5] == config.controller_pid
                && config.controller_audit_token[1] == config.controller_uid
                && config.controller_uid == unsafe { libc::geteuid() }
                && config.controller_start_seconds > 0
                && config.controller_start_micros < 1_000_000
                && path.file_name() == Some("broker.json".as_ref())
                && Some(config.socket_path.as_path())
                    == path.parent().map(|p| p.join("broker.sock")).as_deref(),
            "source_config_invalid"
        );
        Ok(config)
    }
}

/// Read one stdio MCP line without permitting an unbounded line allocation.
async fn line<R: AsyncBufRead + Unpin>(reader: &mut R) -> Result<Option<Vec<u8>>> {
    let mut result = Vec::new();
    loop {
        let bytes = if result.is_empty() {
            reader.fill_buf().await?
        } else {
            timeout(IDLE, reader.fill_buf()).await??
        };
        if bytes.is_empty() {
            ensure!(result.is_empty(), "source_truncated_stdio_frame");
            return Ok(None);
        }
        let end = bytes.iter().position(|b| *b == b'\n');
        let n = end.unwrap_or(bytes.len());
        ensure!(n <= FRAME_LIMIT - result.len(), "source_frame_too_large");
        result.extend_from_slice(&bytes[..n]);
        reader.consume(n + usize::from(end.is_some()));
        if end.is_some() {
            return Ok(Some(result));
        }
    }
}

pub async fn run_execution_broker_stdio(config_path: &Path) -> Result<()> {
    let config = ClientConfig::read(config_path)?;
    relay(
        &config,
        BufReader::new(tokio::io::stdin()),
        tokio::io::stdout(),
    )
    .await
}

pub(super) async fn relay<R: AsyncBufRead + Unpin, W: tokio::io::AsyncWrite + Unpin>(
    config: &ClientConfig,
    mut input: R,
    mut output: W,
) -> Result<()> {
    while let Some(bytes) = line(&mut input).await? {
        // Each MCP message gets an independently authenticated connection. No
        // live inherited transport is held while a model is idle between calls.
        let (tag, responds) = protocol::classify(&bytes)?;
        let mut socket = timeout(IDLE, UnixStream::connect(&config.socket_path)).await??;
        identity::verify_server(socket.as_fd(), &config.controller_audit_token)?;
        let hello = timeout(IDLE, async {
            ensure!(socket.read_u8().await? == b'H', "source_endpoint_mismatch");
            let size = socket.read_u32().await? as usize;
            ensure!(size > 0 && size <= 1024, "source_endpoint_mismatch");
            let mut hello = vec![0; size];
            socket.read_exact(&mut hello).await?;
            serde_json::from_slice::<serde_json::Value>(&hello)
                .map_err(|_| anyhow::anyhow!("source_endpoint_invalid"))
        })
        .await??;
        ensure!(
            hello
                == serde_json::json!({"schema":"execution_source_broker_v1","scope_id":config.scope_id,
            "controller_epoch":config.controller_epoch}),
            "source_endpoint_mismatch"
        );
        timeout(IDLE, super::write_frame(&mut socket, tag, &bytes)).await??;
        if responds {
            let response = timeout(IDLE, async {
                ensure!(socket.read_u8().await? == b'J', "source_invalid_response");
                super::read_payload(&mut socket).await
            })
            .await
            .context("source_response_timeout")??;
            output.write_all(&response).await?;
            output.write_all(b"\n").await?;
            output.flush().await?;
        }
    }
    Ok(())
}
