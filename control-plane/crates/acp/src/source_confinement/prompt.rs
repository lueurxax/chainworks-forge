//! The one-shot stdin handoff retained by the transport. An observer can only
//! attempt the bounded prefix already bound to this observed provider.
use super::{ObservedSourceConfinement, PromptGate};
use anyhow::{ensure, Context, Result};
use serde_json::Value;
use std::io;
use std::os::fd::{AsFd, AsRawFd, BorrowedFd};
use tokio::{io::unix::AsyncFd, process::ChildStdin};

pub struct PromptHandoff<'a> {
    pipe: BorrowedFd<'a>,
    proof: &'a ObservedSourceConfinement,
    prefix: &'a [u8],
}

pub struct PromptProgress(usize);

impl PromptHandoff<'_> {
    pub fn belongs_to(&self, proof: &ObservedSourceConfinement) -> bool {
        std::sync::Arc::ptr_eq(&self.proof.prepared, &proof.prepared)
            && self.proof.identity == proof.identity
    }

    /// Called once inside the final Agent/claim writer reservation. This fd is
    /// the provider stdin already registered by Tokio in nonblocking mode.
    pub fn try_write(self) -> Result<PromptProgress> {
        self.proof.verify_live_root()?;
        let fd = self.pipe.as_raw_fd();
        let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
        ensure!(
            flags >= 0 && flags & libc::O_NONBLOCK != 0,
            "source_prompt_pipe_blocking"
        );
        let n = unsafe { libc::write(fd, self.prefix.as_ptr().cast(), self.prefix.len()) };
        if n < 0 {
            let error = io::Error::last_os_error();
            if error.kind() == io::ErrorKind::WouldBlock {
                return Ok(PromptProgress(0));
            }
            return Err(error.into());
        }
        ensure!(n > 0, "source_prompt_pipe_closed");
        Ok(PromptProgress(n as usize))
    }
}

// Encode actual text first, keeping the offset independent of escaped IDs,
// map ordering, and arbitrary occurrences of framing strings in prompt data.
fn frame(packet: &Value) -> Result<(Vec<u8>, usize)> {
    let params = &packet["params"];
    let mut line = br#"{"params":{"prompt":["#.to_vec();
    let mut protected_end = None;
    for (i, block) in params["prompt"]
        .as_array()
        .context("missing prompt blocks")?
        .iter()
        .enumerate()
    {
        ensure!(
            block["type"] == "text" && block.as_object().is_some_and(|o| o.len() == 2),
            "unsupported confined prompt block"
        );
        if i > 0 {
            line.push(b',');
        }
        line.extend_from_slice(br#"{"text":"#);
        let text = block["text"].as_str().context("missing prompt text")?;
        if protected_end.is_none() {
            if let Some(first) = text.chars().next() {
                // Opening quote plus the entire first encoded character.
                protected_end = Some(line.len() + serde_json::to_vec(&first)?.len() - 1);
            }
        }
        serde_json::to_writer(&mut line, text)?;
        line.extend_from_slice(br#","type":"text"}"#);
    }
    line.extend_from_slice(br#"],"sessionId":"#);
    serde_json::to_writer(&mut line, &params["sessionId"])?;
    line.extend_from_slice(br#"},"method":"session/prompt","jsonrpc":"2.0","id":"#);
    serde_json::to_writer(&mut line, &packet["id"])?;
    line.extend_from_slice(b"}\n");
    // A wholly empty prompt still requires an authorized handoff.
    let end = protected_end.unwrap_or(line.len());
    Ok((line, end))
}

impl PromptGate {
    pub(crate) async fn handoff_prefix(
        &self,
        req: &crate::ExecutionRequest,
        stdin: &ChildStdin,
        packet: &Value,
    ) -> Result<(Vec<u8>, usize)> {
        let (line, protected_end) = frame(packet)?;
        self.before_prompt(req).await?;
        crate::prompt_observation::sending();
        let pipe = AsyncFd::with_interest(
            stdin.as_fd().try_clone_to_owned()?,
            tokio::io::Interest::WRITABLE,
        )?;
        let mut offset = 0;
        while offset < protected_end {
            let mut ready = pipe.writable().await?;
            let end = protected_end.min(offset + 4096);
            let progress = self
                .observer
                .handoff_prompt(PromptHandoff {
                    pipe: pipe.get_ref().as_fd(),
                    proof: &self.proof,
                    prefix: &line[offset..end],
                })
                .await?;
            if progress.0 == 0 {
                ready.clear_ready();
            }
            offset += progress.0;
        }
        Ok((line, offset))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn protected_boundary_uses_actual_encoded_text_after_empty_block() -> Result<()> {
        for text in ["\"secret", "\nsecret", "λsecret"] {
            let packet = serde_json::json!({"jsonrpc":"2.0","id":13,"method":"session/prompt","params":{
                "sessionId":"unrelated-id","prompt":[{"type":"text","text":""},{"type":"text","text":text}]}});
            let (line, end) = frame(&packet)?;
            assert_eq!(serde_json::from_slice::<Value>(&line)?, packet);
            assert!(line[end..].starts_with(b"secret"));
        }
        Ok(())
    }
}
