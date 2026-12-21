//! Native release subprocesses run outside the provider watchdog. Own their
//! process group until wait succeeds, including when a lease or task is lost.
use anyhow::{bail, ensure, Context, Result};
use std::process::{Output, Stdio};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::{Child, Command};

struct RunningGroup(Option<Child>);

impl RunningGroup {
    fn terminate(&mut self) -> Option<Child> {
        let mut child = self.0.take()?;
        if let Some(pid) = child.id() {
            // SAFETY: process_group(0) below starts a new group with the
            // unreaped child's PID. Never signal a PGID after wait returned.
            unsafe {
                libc::killpg(pid as libc::pid_t, libc::SIGKILL);
            }
            let _ = child.start_kill();
        }
        Some(child)
    }
}

impl Drop for RunningGroup {
    fn drop(&mut self) {
        if let Some(mut child) = self.terminate() {
            // A lease loss or outer timeout can drop this future at any await.
            // Signal synchronously, then let the runtime reap the direct child.
            // kill_on_drop retains Tokio's reaper as fallback at shutdown.
            if let Ok(handle) = tokio::runtime::Handle::try_current() {
                handle.spawn(async move {
                    let _ = child.wait().await;
                });
            }
        }
    }
}

async fn capture(pipe: Option<impl AsyncRead + Unpin>) -> Result<Vec<u8>> {
    const LIMIT: u64 = 8 * 1024 * 1024;
    let mut bytes = vec![];
    if let Some(pipe) = pipe {
        pipe.take(LIMIT + 1).read_to_end(&mut bytes).await?;
        ensure!(
            bytes.len() as u64 <= LIMIT,
            "release command output exceeded limit"
        );
    }
    Ok(bytes)
}

pub(super) async fn run(command: &mut Command, budget: Duration) -> Result<Output> {
    let child = command
        .process_group(0)
        .kill_on_drop(true)
        .stdin(Stdio::null())
        .spawn()
        .context("spawn native release command")?;
    let mut group = RunningGroup(Some(child));
    let result = tokio::time::timeout(budget, async {
        let child = group.0.as_mut().expect("owned native release process");
        // Drain concurrently before wait so descendants holding either pipe
        // stay in the guarded group even if the group leader has exited.
        let (stdout, stderr) =
            tokio::try_join!(capture(child.stdout.take()), capture(child.stderr.take()))?;
        let status = child.wait().await?;
        group.0 = None;
        Ok::<_, anyhow::Error>(Output {
            status,
            stdout,
            stderr,
        })
    })
    .await;
    if let Some(mut child) = group.terminate() {
        let _ = tokio::time::timeout(Duration::from_secs(1), child.wait()).await;
    }
    match result {
        Ok(output) => output,
        Err(_) => bail!("native release command deadline expired"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn p117_dropped_release_future_kills_descendant_holding_pipe_after_leader_exit(
    ) -> Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path().to_owned();
        let task = tokio::spawn(async move {
            run(
                Command::new("/bin/sh")
                    .current_dir(root)
                    .args(["-c", "sleep 30 & echo $! > child.pid; exit 0"])
                    .stdout(Stdio::piped())
                    .stderr(Stdio::null()),
                Duration::from_secs(20),
            )
            .await
        });
        let file = temp.path().join("child.pid");
        let pid: i32 = tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                if let Some(pid) = std::fs::read_to_string(&file)
                    .ok()
                    .and_then(|s| s.trim().parse().ok())
                {
                    break pid;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await?;
        task.abort();
        ensure!(
            task.await.unwrap_err().is_cancelled(),
            "unexpected release task completion"
        );
        tokio::time::timeout(Duration::from_secs(2), async {
            // Signal zero checks liveness of the private fixture child.
            while unsafe { libc::kill(pid, 0) } == 0 {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .context("orphaned release descendant")?;
        Ok(())
    }
}
