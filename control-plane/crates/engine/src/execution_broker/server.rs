use super::*;
use chrono::Utc;
use serde_json::{json, Value};
use std::os::fd::AsFd;
use std::sync::Weak;
use tokio::time::timeout;

pub(super) async fn listen(
    scope: Weak<ExecutionBrokerScope>,
    listener: UnixListener,
    mut closed: watch::Receiver<bool>,
) {
    let streams = Arc::new(Semaphore::new(4));
    let mut tasks = tokio::task::JoinSet::new();
    loop {
        let socket = tokio::select! {biased;
            _=closed.wait_for(|done|*done)=>break,
            Some(_)=tasks.join_next(),if !tasks.is_empty()=>continue,
            result=listener.accept()=>match result{Ok((socket,_))=>socket,Err(_)=>break},
        };
        let Some(scope) = scope.upgrade() else { break };
        let Ok(permit) = streams.clone().try_acquire_owned() else {
            continue;
        };
        if scope
            .live()
            .and_then(|p| p.authorize_socket_peer(socket.as_fd()))
            .is_err()
        {
            continue;
        }
        tasks.spawn(async move {
            let _slot = permit;
            let _ = serve(&scope, socket).await;
        });
    }
    drop(listener);
    tasks.shutdown().await;
}

async fn serve(scope: &ExecutionBrokerScope, mut socket: UnixStream) -> Result<()> {
    // One request per connection. The stdio client leaves stdin available for the
    // next MCP request; the socket peer and cancellation are checked anew.
    let hello = json!({"schema":"execution_source_broker_v1","scope_id":scope.record.scope_id(),"controller_epoch":scope.epoch});
    timeout(
        IDLE,
        write_frame(&mut socket, b'H', &serde_json::to_vec(&hello)?),
    )
    .await??;
    let tag = timeout(IDLE, socket.read_u8()).await??;
    let arrival = Utc::now().timestamp_millis();
    #[cfg(test)]
    scope.hooks.after_tag.wait().await;
    let admitted = scope
        .prompt_admitted
        .load(std::sync::atomic::Ordering::Acquire);
    ensure!(matches!(tag, b'S' | b'R' | b'M'), "source_frame_invalid");
    let operation = Arc::new(scope.operations.clone().try_acquire_owned()?);
    let payload = timeout(IDLE, read_payload(&mut socket)).await??;
    let req = protocol::Request::parse(&payload)?;
    ensure!(req.tag() == tag, "source_method_tag_mismatch");
    scope.live()?.authorize_socket_peer(socket.as_fd())?;
    scope.record.require_observed().await?;
    let id = req.id.clone();
    let started = std::time::Instant::now();
    let result = if matches!(tag, b'S' | b'R') && !admitted {
        Err(anyhow::anyhow!("source_prompt_not_admitted"))
    } else {
        dispatch(scope, req, arrival, operation.clone()).await
    };
    let (result, is_read) = match result {
        Ok(Some(data)) => (json!({"jsonrpc":"2.0","id":id,"result":data}), tag == b'R'),
        Ok(None) => return Ok(()),
        Err(error) if error.is::<db::repos::execution_source_scopes::InputReleaseDenied>() => {
            return Err(error);
        }
        Err(error) => {
            if tag == b'S' {
                let reason = if !admitted {
                    "admission"
                } else if error.is::<serde_json::Error>() {
                    "encoding"
                } else {
                    match error.to_string().as_str() {
                        "source_submission_binding_mismatch" => "binding",
                        "source_submission_invalid" => "invalid",
                        _ => "submission",
                    }
                };
                tracing::warn!(reason, elapsed_ms = started.elapsed().as_millis() as u64,
                    "Broker refused submission");
            }
            // Contain storage details, config paths and denied source identities.
            let (code, message) =
                match error.downcast_ref::<db::repos::workflow_outputs::OutputError>() {
                    Some(db::repos::workflow_outputs::OutputError::IdempotencyConflict) => {
                        (-32009, "workflow_output_idempotency_conflict")
                    }
                    _ => (-32001, "operation_unavailable"),
                };
            (
                json!({"jsonrpc":"2.0","id":id,"error":{"code":code,"message":message}}),
                false,
            )
        }
    };
    if is_read {
        let (frame, protected_end) = encode_read(&result)?;
        timeout(IDLE, socket.writable()).await??;
        #[cfg(test)]
        scope.hooks.after_fetch.wait().await;
        scope.record.admit_sources(&scope.sources).await?;
        #[cfg(test)]
        scope.hooks.after_admission.wait().await;
        return handoff_read(scope, &mut socket, &frame, protected_end).await;
    }
    let bytes = encode(&result)?;
    scope.live()?.authorize_socket_peer(socket.as_fd())?;
    timeout(IDLE, write_frame(&mut socket, b'J', &bytes)).await??;
    Ok(())
}

struct Bounded(Vec<u8>);
impl std::io::Write for Bounded {
    fn write(&mut self, chunk: &[u8]) -> std::io::Result<usize> {
        if chunk.len() > FRAME_LIMIT - self.0.len() {
            return Err(std::io::Error::other("source_frame_too_large"));
        }
        self.0.extend_from_slice(chunk);
        Ok(chunk.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}
fn encode(value: &Value) -> Result<Vec<u8>> {
    let mut buffer = Bounded(Vec::new());
    serde_json::to_writer(&mut buffer, value)?;
    Ok(buffer.0)
}

// Place the body first so the protected offset is known during serialization,
// independently of caller-controlled IDs, string escapes and JSON map ordering.
fn encode_read(reply: &Value) -> Result<(Vec<u8>, usize)> {
    let body = reply["result"]["content"][0]["text"]
        .as_str()
        .context("source_invalid_response")?;
    let mut buffer = Bounded(Vec::new());
    buffer.write_all(br#"{"jsonrpc":"2.0","result":{"content":[{"type":"text","text":"#)?;
    // The string serializer emits an opening quote followed by the encoded body.
    // For an empty body, the closing quote is its complete representation.
    let protected_end = 5 + buffer.0.len() + 2;
    serde_json::to_writer(&mut buffer, body)?;
    buffer.write_all(br#"}],"structuredContent":"#)?;
    serde_json::to_writer(&mut buffer, &reply["result"]["structuredContent"])?;
    buffer.write_all(br#","isError":false},"id":"#)?;
    serde_json::to_writer(&mut buffer, &reply["id"])?;
    buffer.write_all(b"}")?;
    let len = buffer.0.len() as u32;
    buffer
        .0
        .splice(..0, std::iter::once(b'J').chain(len.to_be_bytes()));
    Ok((buffer.0, protected_end))
}

async fn handoff_read(
    scope: &ExecutionBrokerScope,
    socket: &mut UnixStream,
    frame: &[u8],
    protected_end: usize,
) -> Result<()> {
    let mut offset = 0;
    timeout(IDLE, async {
        while offset < protected_end {
            socket.writable().await?;
            let end = protected_end;
            #[cfg(test)]
            let end = if scope
                .hooks
                .prefix_only
                .enabled
                .load(std::sync::atomic::Ordering::Acquire)
                && offset == 0
            {
                5
            } else {
                end
            };
            let written = scope.record.with_handoff(
                &scope.sources,
                || {
                    scope.live()?.authorize_socket_peer(socket.as_fd())?;
                    match socket.try_write(&frame[offset..end]) {
                        Ok(0) => anyhow::bail!("source_channel_closed"),
                        Ok(n) => Ok(n),
                        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => Ok(0),
                        Err(e) => Err(e.into()),
                    }
                },
            )
            .await?;
            offset += written;
            #[cfg(test)]
            if offset > 0 && offset < protected_end {
                scope.hooks.prefix_only.wait().await;
            }
        }
        Ok::<(), anyhow::Error>(())
    })
    .await??;
    timeout(IDLE, socket.write_all(&frame[offset..])).await??;
    Ok(())
}

async fn dispatch(
    scope: &ExecutionBrokerScope,
    req: protocol::Request<'_>,
    arrival: i64,
    operation: Arc<tokio::sync::OwnedSemaphorePermit>,
) -> Result<Option<Value>> {
    if req.method != "tools/call" {
        return protocol::metadata(&req);
    }
    let call = req.call.context("source_invalid_call")?;
    let facts = scope.record.active().facts();
    let data = match call.name.as_ref() {
        protocol::SUBMIT | "workflow_outputs_submit" => {
            let args: protocol::Submission = serde_json::from_str(call.arguments.get())?;
            ensure!(
                args.run_id.is_none_or(|v| v == facts.run_id)
                    && args
                        .stage_execution_id
                        .as_ref()
                        .is_none_or(|v| v == &facts.stage_execution_id)
                    && args
                        .agent_execution_id
                        .as_ref()
                        .is_none_or(|v| v == &facts.agent_execution_id)
                    && args
                        .expected_generation
                        .is_none_or(|v| v == facts.generation)
                    && args
                        .outputs
                        .keys()
                        .all(|name| facts.allowed_outputs.contains(name)),
                "source_submission_binding_mismatch"
            );
            ensure!(
                !args.idempotency_key.is_empty() && args.idempotency_key.len() <= 1024,
                "source_submission_invalid"
            );
            let execution = facts.agent_execution_id.clone();
            #[cfg(test)]
            let arrivals = scope.hooks.arrivals.clone();
            scope.record.submit_with_agent_sources(&args.idempotency_key,&args.outputs,arrival,&scope.sources,move||{
                tracing::info!(agent_execution_id=%execution,native_received_at_ms=arrival,"review_storage_native_arrival");
                #[cfg(test)]
                arrivals.lock().unwrap().push(arrival);
            }).await?;
            json!({"schema_version":1,"status":"staged","run_id":facts.run_id,"stage_execution_id":facts.stage_execution_id,
                "agent_execution_id":facts.agent_execution_id,"expected_generation":facts.generation,"idempotency_key":args.idempotency_key})
        }
        protocol::READ | "workflow_inputs_read_exact" => {
            let source =
                serde_json::from_str::<protocol::ExactRead>(call.arguments.get())?.into_ref()?;
            ensure!(
                facts.visible_inputs.get(&source.name) == Some(&source),
                "source_not_declared"
            );
            let input = scope.record.prepare_input(&source, &scope.sources).await?;
            #[cfg(test)]
            let wait = scope.hooks.fetch_wait.lock().unwrap().take();
            let read = async {
                #[cfg(test)]
                tests::pending_pool_read(
                    wait,
                    scope.hooks.fetch_started.clone(),
                    scope.hooks.fetch_count.clone(),
                )
                .await?;
                #[cfg(test)]
                {
                    let gate = scope.hooks.file_gate.lock().unwrap().take();
                    if let Some((path, release)) = gate {
                        let started = scope.hooks.fetch_started.clone();
                        db::repos::workflow_outputs::scoped_body_read::native_file(move || {
                            started.notify_one();
                            release.recv()?;
                            Ok(std::fs::read(path)?)
                        })
                        .await?;
                    }
                }
                crate::workflow_bundle::read_scoped_input(&input).await
            };
            let record = timeout(
                Duration::from_secs(2),
                db::repos::workflow_outputs::scoped_body_read::with_owner(operation, read),
            )
            .await??;
            ensure!(
                record.run_id == source.run_id
                    && record.generation == source.producing_generation
                    && record.name == source.name
                    && record.content.len() <= FRAME_LIMIT
                    && record.sha256 == source.source_sha256
                    && db::evidence_spool::sha256_hex(record.content.as_bytes())
                        == source.source_sha256,
                "source_read_integrity"
            );
            return Ok(Some(
                json!({"content":[{"type":"text","text":record.content}],"structuredContent":{"source":source},"isError":false}),
            ));
        }
        _ => anyhow::bail!("source_method_unavailable"),
    };
    Ok(Some(protocol::tool_result(data)))
}
