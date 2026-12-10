//! One bounded HTTP/1 request to a daemon-selected numeric loopback endpoint.
use std::{net::SocketAddr, time::Duration};

use anyhow::{ensure, Context, Result};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::TcpStream,
    time::timeout,
};

use super::Evidence;
use crate::prompt_observation::{self, SendEvidence};

const HEADER_LIMIT: usize = 16 * 1024;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(3);

pub(super) async fn request(
    endpoint: SocketAddr,
    body: Option<&[u8]>,
    cap: usize,
    evidence: &mut Evidence,
) -> Result<Vec<u8>> {
    let mut stream = timeout(CONNECT_TIMEOUT, TcpStream::connect(endpoint))
        .await
        .context("ollama_text_connect_timeout")??;
    let (method, path, length) = match body {
        None => ("GET", "/api/tags", 0),
        Some(payload) => ("POST", "/api/chat", payload.len()),
    };
    let header = format!("{method} {path} HTTP/1.1\r\nHost: {endpoint}\r\nContent-Type: application/json\r\nAccept: application/json\r\nContent-Length: {length}\r\nConnection: close\r\n\r\n");
    if body.is_some() {
        evidence.attempted = true;
        prompt_observation::sending();
    }
    stream.write_all(header.as_bytes()).await?;
    if let Some(payload) = body {
        stream.write_all(payload).await?;
        stream.flush().await?;
        evidence.flushed_at = Some(evidence.started.elapsed().as_millis() as u64);
        prompt_observation::sent(SendEvidence::Flushed).await;
    }
    response(BufReader::new(stream), cap).await
}

async fn line(reader: &mut BufReader<TcpStream>, remaining: &mut usize) -> Result<Vec<u8>> {
    let mut line = Vec::new();
    loop {
        let chunk = reader.fill_buf().await?;
        ensure!(!chunk.is_empty(), "ollama_text_incomplete_http_response");
        let end = chunk.iter().position(|byte| *byte == b'\n');
        let count = end.map_or(chunk.len(), |index| index + 1);
        *remaining = remaining
            .checked_sub(count)
            .context("ollama_text_http_metadata_limit")?;
        line.extend_from_slice(&chunk[..count]);
        reader.consume(count);
        if end.is_some() {
            ensure!(line.ends_with(b"\r\n"), "ollama_text_invalid_http_line");
            line.truncate(line.len() - 2);
            return Ok(line);
        }
    }
}

async fn response(mut reader: BufReader<TcpStream>, cap: usize) -> Result<Vec<u8>> {
    let mut meta = HEADER_LIMIT;
    let status = line(&mut reader, &mut meta).await?;
    ensure!(
        status.starts_with(b"HTTP/1.1 200 ") || status.starts_with(b"HTTP/1.0 200 "),
        "ollama_text_http_status_rejected"
    );
    let mut length: Option<usize> = None;
    let mut chunked = false;
    loop {
        let header = line(&mut reader, &mut meta).await?;
        if header.is_empty() {
            break;
        }
        let (name, value) = std::str::from_utf8(&header)?
            .split_once(':')
            .context("ollama_text_invalid_http_header")?;
        ensure!(
            !name.is_empty() && name.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-'),
            "ollama_text_invalid_http_header"
        );
        if name.eq_ignore_ascii_case("content-length") {
            ensure!(length.is_none(), "ollama_text_duplicate_http_length");
            length = Some(value.trim().parse()?);
        } else if name.eq_ignore_ascii_case("transfer-encoding") {
            ensure!(
                !chunked && value.trim().eq_ignore_ascii_case("chunked"),
                "ollama_text_unsupported_http_encoding"
            );
            chunked = true;
        } else if name.eq_ignore_ascii_case("content-encoding") {
            ensure!(
                value.trim().eq_ignore_ascii_case("identity"),
                "ollama_text_unsupported_http_encoding"
            );
        }
    }
    ensure!(
        !(chunked && length.is_some()),
        "ollama_text_ambiguous_http_length"
    );
    if let Some(length) = length {
        ensure!(length <= cap, "ollama_text_http_body_limit");
        let mut bytes = vec![0; length];
        reader.read_exact(&mut bytes).await?;
        return Ok(bytes);
    }
    let mut bytes = Vec::new();
    if !chunked {
        reader.take(cap as u64 + 1).read_to_end(&mut bytes).await?;
        ensure!(bytes.len() <= cap, "ollama_text_http_body_limit");
        return Ok(bytes);
    }
    loop {
        let size = line(&mut reader, &mut meta).await?;
        let size = usize::from_str_radix(std::str::from_utf8(&size)?, 16)?;
        if size == 0 {
            ensure!(
                line(&mut reader, &mut meta).await?.is_empty(),
                "ollama_text_unexpected_http_trailer"
            );
            return Ok(bytes);
        }
        let offset = bytes.len();
        ensure!(size <= cap - offset, "ollama_text_http_body_limit");
        bytes.resize(offset + size, 0);
        reader.read_exact(&mut bytes[offset..]).await?;
        ensure!(
            line(&mut reader, &mut meta).await?.is_empty(),
            "ollama_text_invalid_http_chunk"
        );
    }
}
