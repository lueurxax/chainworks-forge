use anyhow::Result;
use std::os::fd::AsFd;
use tokio::net::{UnixListener, UnixStream};

#[cfg(target_os = "macos")]
#[tokio::test]
async fn verifies_actual_socket_peer_including_pid_version_before_sending() -> Result<()> {
    let dir = tempfile::tempdir_in("/private/tmp")?;
    let path = dir.path().join("broker.sock");
    let listener = UnixListener::bind(&path)?;
    let socket = UnixStream::connect(&path).await?;
    let (_accepted, _) = listener.accept().await?;
    let mut expected = super::identity::own_token()?;
    super::identity::verify_server(socket.as_fd(), &expected)?;
    expected[7] = expected[7].wrapping_add(1);
    let check = super::identity::verify_server(socket.as_fd(), &expected);
    assert!(check.is_err(), "bridge accepted stale daemon PID version");
    Ok(())
}

#[cfg(target_os = "macos")]
mod native;

#[cfg(target_os = "macos")]
#[tokio::test]
async fn stale_endpoint_greeting_receives_no_rpc_bytes_from_stdio_relay() -> Result<()> {
    use super::{client, identity, write_frame};
    use tokio::io::AsyncReadExt;
    let temp = tempfile::tempdir_in("/private/tmp")?;
    let path = temp.path().join("broker.sock");
    let listener = UnixListener::bind(&path)?;
    let own = identity::current_controller_identity()?;
    let config = client::ClientConfig {
        schema: "execution_source_broker_v1".into(),
        scope_id: "owned-scope".into(),
        controller_epoch: uuid::Uuid::new_v4(),
        socket_path: path,
        controller_pid: own.pid,
        controller_uid: own.uid,
        controller_start_seconds: own.start_seconds,
        controller_start_micros: own.start_micros,
        controller_audit_token: identity::own_token()?,
    };
    let stale = serde_json::to_vec(
        &serde_json::json!({"schema":config.schema,"scope_id":config.scope_id,"controller_epoch":uuid::Uuid::new_v4()}),
    )?;
    let server = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await?;
        write_frame(&mut socket, b'H', &stale).await?;
        let mut bytes = Vec::new();
        socket.read_to_end(&mut bytes).await?;
        Ok::<_, anyhow::Error>(bytes)
    });
    let packet=b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/call\",\"params\":{\"name\":\"workflow_outputs.submit\",\"arguments\":{\"outputs\":{\"a\":\"owned content\"},\"idempotency_key\":\"once\"}}}\n";
    assert!(client::relay(&config, &packet[..], tokio::io::sink())
        .await
        .is_err());
    assert!(server.await??.is_empty());
    Ok(())
}

#[tokio::test]
async fn oversized_frame_is_rejected_before_body_allocation_or_read() -> Result<()> {
    use tokio::io::AsyncWriteExt;
    let (mut client, mut server) = UnixStream::pair()?;
    client.write_u32(super::FRAME_LIMIT as u32 + 1).await?;
    let error = tokio::time::timeout(
        std::time::Duration::from_secs(1),
        super::read_payload(&mut server),
    )
    .await?
    .unwrap_err();
    assert_eq!(error.to_string(), "source_frame_out_of_bounds");
    Ok(())
}

#[derive(Default)]
pub(super) struct Pause {
    pub enabled: std::sync::atomic::AtomicBool,
    pub reached: tokio::sync::Notify,
    pub resume: tokio::sync::Notify,
}
impl Pause {
    pub async fn wait(&self) {
        if self
            .enabled
            .swap(false, std::sync::atomic::Ordering::AcqRel)
        {
            self.reached.notify_one();
            self.resume.notified().await;
        }
    }
}
#[derive(Default)]
pub(super) struct Hooks {
    pub after_fetch: Pause,
    pub after_admission: Pause,
    pub after_tag: Pause,
    pub prefix_only: Pause,
    pub file_gate: std::sync::Mutex<Option<(std::path::PathBuf, std::sync::mpsc::Receiver<()>)>>,
    pub fetch_wait: std::sync::Mutex<Option<sqlx::PgPool>>,
    pub fetch_started: std::sync::Arc<tokio::sync::Notify>,
    pub fetch_count: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    pub arrivals: std::sync::Arc<std::sync::Mutex<Vec<i64>>>,
}

#[test]
fn metadata_payload_has_a_small_independent_budget() {
    let packet = serde_json::to_vec(&serde_json::json!({"jsonrpc":"2.0","id":4,"method":"ping",
        "params":{"ignored":vec![0;9000]}}))
    .unwrap();
    assert!(
        super::protocol::classify(&packet).is_err(),
        "large metadata payload was accepted"
    );
}

#[tokio::test]
async fn malformed_stdio_reports_no_caller_text() -> Result<()> {
    let c = super::client::ClientConfig {
        schema: "test".into(),
        scope_id: "test".into(),
        controller_epoch: uuid::Uuid::new_v4(),
        socket_path: "/unused".into(),
        controller_pid: 1,
        controller_uid: 1,
        controller_start_seconds: 1,
        controller_start_micros: 1,
        controller_audit_token: [0; 8],
    };
    let bytes = br#"{"jsonrpc":"2.0","id":1,"method":"ping","owned-secret-canary":"synthetic"}
"#;
    let mut output = Vec::new();
    let err = super::client::relay(&c, &bytes[..], &mut output)
        .await
        .unwrap_err();
    assert!(output.is_empty());
    assert!(
        !format!("{err:?}").contains("owned-secret-canary"),
        "stderr contains caller text"
    );
    Ok(())
}

pub(super) struct ActiveFetch(pub std::sync::Arc<std::sync::atomic::AtomicUsize>);
impl Drop for ActiveFetch {
    fn drop(&mut self) {
        self.0.fetch_sub(1, std::sync::atomic::Ordering::Release);
    }
}
pub(super) async fn pending_pool_read(
    wait: Option<sqlx::PgPool>,
    started: std::sync::Arc<tokio::sync::Notify>,
    count: std::sync::Arc<std::sync::atomic::AtomicUsize>,
) -> Result<()> {
    if let Some(wait) = wait {
        count.fetch_add(1, std::sync::atomic::Ordering::Release);
        let _fetch = ActiveFetch(count);
        started.notify_one();
        let _conn = wait.acquire().await?;
    }
    Ok(())
}

#[test]
fn tiny_token_budget_stops_before_decoding_remaining_params() {
    // Invalid trailing UTF-8 would fail a full JSON decoder. The small token
    // budget must reject while scanning the shallow collection prefix.
    let bytes = b"[0,0,0,0,0,0,0,0,0,0,\xff]";
    assert_eq!(
        super::protocol::check_structure(bytes, 4)
            .unwrap_err()
            .to_string(),
        "source_rpc_shape_limit"
    );
}

#[test]
fn escaped_method_tool_name_and_id_preserve_the_same_rpc() -> Result<()> {
    use super::protocol;
    for (plain, escaped, tag) in [
        (
            r#"{"jsonrpc":"2.0","id":"a","method":"tools/list"}"#,
            r#"{"jsonrpc":"2.0","id":"\u0061","method":"tools\/list"}"#,
            b'M',
        ),
        (
            r#"{"jsonrpc":"2.0","id":9,"method":"tools/call","params":{"name":"workflow_outputs.submit","arguments":{"outputs":{"a":"x"},"idempotency_key":"f"}}}"#,
            r#"{"jsonrpc":"2.0","id":9,"method":"tools\/call","params":{"name":"workflow_outputs\u002esubmit","arguments":{"outputs":{"a":"x"},"idempotency_key":"f"}}}"#,
            b'S',
        ),
        (
            r#"{"jsonrpc":"2.0","id":9,"method":"initialize","params":{"protocolVersion":"2025-03-26"}}"#,
            r#"{"jsonrpc":"\u0032.0","id":9,"method":"initialize","params":{"protocolVersion":"2025\u002d03-26"}}"#,
            b'M',
        ),
    ] {
        let first = protocol::Request::parse(plain.as_bytes())?;
        let second = protocol::Request::parse(escaped.as_bytes())?;
        assert_eq!(protocol::classify(escaped.as_bytes())?, (tag, true));
        assert_eq!(first.id, second.id);
        assert_eq!(first.method, second.method);
        if tag == b'M' {
            assert_eq!(protocol::metadata(&first)?, protocol::metadata(&second)?);
        }
    }
    let id = r"\u0061".repeat(1024);
    let valid = format!(r#"{{"jsonrpc":"2.0","method":"ping","id":"{id}"}}"#);
    assert_eq!(
        protocol::Request::parse(valid.as_bytes())?.id,
        Some(serde_json::json!("a".repeat(1024)))
    );
    let too_long = valid.replace(&id, &format!("{id}x"));
    assert!(protocol::classify(too_long.as_bytes()).is_err());
    Ok(())
}
