//! Agent processes that an earlier daemon started and did not see to the end.
//!
//! A daemon that crashed, or lost its machine, leaves its agents recorded as
//! running. They usually leave with their input stream. A process that is gone
//! is recorded; one that is still there, or cannot be identified, is not.

use crate::shutdown_service::{check_process_alive, process_identity};
use anyhow::Result;
use db::repos::provider_sessions::{self, ProcessEnd, RunningProcess};
use sqlx::PgPool;
use std::time::Duration;
use tracing::{info, warn};

const FIRST_PAUSE: Duration = Duration::from_secs(1);
const LAST_PAUSE: Duration = Duration::from_secs(60);

pub struct OrphanedAgents(Vec<RunningProcess>);

impl OrphanedAgents {
    /// Call before this daemon starts agents of its own.
    pub async fn find(pool: &PgPool) -> Result<Self> {
        Ok(Self(provider_sessions::find_running_processes(pool).await?))
    }

    /// Record the processes that are gone and return how many are not.
    pub async fn settle(&mut self, pool: &PgPool) -> usize {
        for agent in std::mem::take(&mut self.0) {
            if !is_gone(&agent) {
                self.0.push(agent);
                continue;
            }
            // A session that was opened again in the meantime has a new process.
            let RunningProcess { provider_session_id: session, run_id: run, process } = &agent;
            let recorded = provider_sessions::record_process_end(pool, session, run, process.id, ProcessEnd::Orphan).await;
            if let Err(error) = recorded {
                warn!(run_id = %run, process_id = process.id, error = %error, "The end of an orphaned agent is not recorded yet");
                self.0.push(agent);
            }
        }
        self.0.len()
    }

    /// Follow the processes until all of them are recorded.
    pub async fn follow(mut self, pool: PgPool) {
        let (found, mut pause) = (self.0.len(), FIRST_PAUSE);
        while self.settle(&pool).await > 0 {
            tokio::time::sleep(pause).await;
            pause = (pause * 2).min(LAST_PAUSE);
        }
        if found > 0 {
            info!(found, "The agents of an earlier daemon are gone");
        }
    }
}

fn is_gone(agent: &RunningProcess) -> bool {
    let process = &agent.process;
    if check_process_alive(process.id) {
        // The number of the agent now belongs to another process, which is
        // possible only after the whole group of the agent has left.
        return process_identity(process.id).is_some_and(|current| current != *process);
    }
    // Agents lead their own process group.
    let Ok(group) = i32::try_from(process.id) else { return false };
    // Safety: signal 0 only asks whether the group has members.
    unsafe { libc::killpg(group, 0) != 0 && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH) }
}

#[cfg(all(test, unix))]
mod tests;
