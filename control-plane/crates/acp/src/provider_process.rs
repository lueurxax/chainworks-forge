//! Follows an agent process from its opened session to the end of its group.
//!
//! One task owns the child, so the end is seen however the session ends: closed,
//! failed, interrupted, abandoned, or left by the agent itself. An exited agent
//! is not reaped while its group has other members. Its number cannot pass to an
//! unrelated process until then, so the group can be inspected and signalled.

use crate::transport::signal_process_group;
use crate::{AcpPromptProgressSink, AcpProviderEnd, AcpProviderExit};
use domain::ids::RunId;
use std::io;
use std::os::unix::process::ExitStatusExt;
use std::process::ExitStatus;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;
use tokio::process::Child;
use tokio::signal::unix::{signal, Signal, SignalKind};
use tokio::sync::watch;
use tokio::time::{sleep, timeout, Instant};
use tracing::{debug, error, warn};

/// How long a terminated group may take to leave before it is killed.
const GROUP_GRACE: Duration = Duration::from_secs(2);
/// How long a caller waits for a killed group to disappear, and for the record
/// of an end. Both go on without the caller.
const SETTLE_WAIT: Duration = Duration::from_millis(500);
/// The longest that `stop` and `recorded` take together.
pub(crate) const STOP_LIMIT: Duration = GROUP_GRACE.saturating_add(SETTLE_WAIT.saturating_mul(2));
/// A child signal can be merged with an earlier one, so also look regularly.
const LOOK_AGAIN: Duration = Duration::from_secs(1);
/// Nothing announces the end of a group. Callers wait for it at first.
const LOOK_AT_GROUP: (Duration, Duration) = (Duration::from_millis(20), Duration::from_secs(10));
/// Pauses between attempts to record an exit while the storage refuses it.
const RECORD_RETRIES: [Duration; 4] =
    [Duration::from_secs(1), Duration::from_secs(5), Duration::from_secs(30), Duration::from_secs(120)];

#[derive(Clone, Copy, PartialEq, PartialOrd)]
enum Progress {
    Running,
    Exited,
    Gone,
    Recorded,
}

/// Where the exit of a prompted agent is recorded.
#[derive(Clone)]
pub(crate) struct ExitRecord {
    pub sink: Arc<dyn AcpPromptProgressSink>,
    pub run_id: RunId,
    pub provider_session_id: String,
}

#[derive(Default)]
struct State {
    reaped: bool,
    status: Option<ExitStatus>,
    closing: bool,
    killed: bool,
    stopped: Option<Instant>,
    record: Option<ExitRecord>,
    end: Option<AcpProviderEnd>,
}

struct Shared {
    id: u32,
    state: Mutex<State>,
}

pub(crate) struct ProviderProcess {
    shared: Arc<Shared>,
    progress: watch::Receiver<Progress>,
}

impl ProviderProcess {
    /// Take over a running child. Returns `None` if it was already reaped.
    pub fn follow(child: Child) -> Option<Self> {
        let shared = Arc::new(Shared { id: child.id()?, state: Mutex::default() });
        let (sender, progress) = watch::channel(Progress::Running);
        tokio::spawn(follow(shared.clone(), child, sender));
        Some(Self { shared, progress })
    }

    pub fn id(&self) -> Option<u32> {
        (!self.shared.state().reaped).then_some(self.shared.id)
    }

    pub fn try_status(&self) -> io::Result<Option<ExitStatus>> {
        self.shared.look(&mut self.shared.state())
    }

    /// Record the exit there. A process that ended earlier is recorded now.
    pub fn record_in(&self, record: ExitRecord) {
        let mut state = self.shared.state();
        state.record = Some(record.clone());
        if let Some(end) = state.end {
            tokio::spawn(record.write(self.shared.id, end));
        }
    }

    /// An exit from now on is the answer to a request. Returns `false` if the
    /// agent is not there to be asked.
    pub fn expect_exit(&self) -> bool {
        let mut state = self.shared.state();
        let running = matches!(self.shared.look(&mut state), Ok(None));
        state.closing |= running;
        running
    }

    /// Kill the agent and ask the rest of its group to leave. The follower
    /// kills what does not.
    pub fn terminate(&self) {
        let mut state = self.shared.state();
        let Ok(status) = self.shared.look(&mut state) else { return };
        if state.reaped {
            return;
        }
        // The agent is not reaped, so both numbers are still its own.
        state.stopped.get_or_insert_with(Instant::now);
        signal_process_group(self.shared.id, libc::SIGTERM);
        if status.is_none() {
            state.killed = true;
            // Safety: see above.
            unsafe { libc::kill(self.shared.id as libc::pid_t, libc::SIGKILL) };
        }
    }

    /// Terminate the group and wait until it is gone.
    pub async fn stop(&self) {
        self.terminate();
        let _ = timeout(GROUP_GRACE + SETTLE_WAIT, self.gone()).await;
    }

    /// Wait for the agent itself.
    pub async fn exited(&self) {
        self.reach(Progress::Exited).await;
    }

    /// Wait for the agent and everything that it left in its group.
    pub async fn gone(&self) {
        self.reach(Progress::Gone).await;
    }

    /// Give the record of the end a moment.
    pub async fn recorded(&self) {
        let _ = timeout(SETTLE_WAIT, self.reach(Progress::Recorded)).await;
    }

    async fn reach(&self, progress: Progress) {
        // The sender is dropped when there is nothing more to wait for.
        let _ = self.progress.clone().wait_for(|current| *current >= progress).await;
    }
}

impl Shared {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The exit status, without reaping the process.
    fn look(&self, state: &mut State) -> io::Result<Option<ExitStatus>> {
        if state.status.is_none() {
            if state.reaped {
                return Err(io::Error::other("the exit of the agent was not observed"));
            }
            state.status = exit_of(self.id)?;
        }
        Ok(state.status)
    }
}

impl ExitRecord {
    async fn write(self, process_id: u32, end: AcpProviderEnd) {
        let exit = AcpProviderExit {
            run_id: self.run_id,
            provider_session_id: self.provider_session_id,
            process_id,
            end,
        };
        let mut pauses = RECORD_RETRIES.into_iter();
        while let Err(error) = self.sink.record_provider_exit(exit.clone()).await {
            let Some(pause) = pauses.next() else {
                error!(session_id = %exit.provider_session_id, process_id, error = %error, "The exit of an agent process was not recorded; the next daemon start repeats it");
                return;
            };
            warn!(session_id = %exit.provider_session_id, process_id, error = %error, "The exit of an agent process is not recorded yet");
            sleep(pause).await;
        }
    }
}

async fn follow(shared: Arc<Shared>, mut child: Child, progress: watch::Sender<Progress>) {
    let id = shared.id;
    // Safety: the call only reads the group of a child that is not reaped.
    let leads_group = unsafe { libc::getpgid(id as libc::pid_t) } == id as libc::pid_t;
    let mut children = signal(SignalKind::child()).ok();
    let observed = loop {
        let looked = shared.look(&mut shared.state());
        match looked {
            Ok(Some(_)) => break true,
            Ok(None) => child_changed(&mut children).await,
            Err(error) => {
                warn!(process_id = id, error = %error, "The exit of an agent process cannot be observed");
                break false;
            }
        }
    };
    let status = if observed { None } else { child.wait().await.ok() };
    let _ = progress.send(Progress::Exited);
    let proven = observed && leads_group;
    if proven {
        group_is_gone(&shared).await;
    } else {
        debug!(process_id = id, observed, leads_group, "Nothing proves the end of this agent process group");
    }
    let record = {
        let mut state = shared.state();
        // The agent has exited, so this reaps it without waiting.
        let _ = child.try_wait();
        state.reaped = true;
        state.status = state.status.or(status);
        let end = match (state.killed, state.closing) {
            (true, _) => AcpProviderEnd::Killed,
            (false, true) => AcpProviderEnd::Closed,
            (false, false) => AcpProviderEnd::SelfExit,
        };
        state.end = proven.then_some(end);
        state.record.clone().zip(state.end)
    };
    let _ = progress.send(Progress::Gone);
    if let Some((record, end)) = record {
        record.write(id, end).await;
    }
    let _ = progress.send(Progress::Recorded);
}

async fn child_changed(children: &mut Option<Signal>) {
    let look_again = sleep(LOOK_AGAIN);
    match children {
        Some(children) => tokio::select! { _ = children.recv() => {}, _ = look_again => {} },
        None => look_again.await,
    }
}

/// Wait until the exited agent is the only member of its group. Only a group
/// that was told to leave is killed.
async fn group_is_gone(shared: &Shared) {
    let (started, mut warned) = (Instant::now(), false);
    loop {
        let left = crate::xcode_shim::gate_group_has_children(shared.id);
        if matches!(left, Ok(false)) {
            return;
        }
        let stopped = shared.state().stopped;
        if stopped.is_some_and(|at| at.elapsed() >= GROUP_GRACE) {
            signal_process_group(shared.id, libc::SIGKILL);
        }
        let (pause, at_first) = LOOK_AT_GROUP;
        if started.elapsed() < at_first {
            sleep(pause).await;
            continue;
        }
        if !warned {
            warned = true;
            warn!(process_group_id = shared.id, inspection = ?left, "An agent exited but its process group did not");
        }
        sleep(LOOK_AGAIN).await;
    }
}

/// Look at an exit and leave the process unreaped.
fn exit_of(process: u32) -> io::Result<Option<ExitStatus>> {
    let mut info = std::mem::MaybeUninit::<libc::siginfo_t>::zeroed();
    let options = libc::WEXITED | libc::WNOHANG | libc::WNOWAIT;
    // Safety: `info` is a writable siginfo_t that stays zeroed without a change.
    let info = unsafe {
        if libc::waitid(libc::P_PID, process as libc::id_t, info.as_mut_ptr(), options) != 0 {
            return Err(io::Error::last_os_error());
        }
        info.assume_init()
    };
    if info.si_signo == 0 {
        return Ok(None);
    }
    // Safety: the kernel filled in the record of a child.
    let status = unsafe { info.si_status() };
    Ok(Some(ExitStatus::from_raw(match info.si_code {
        libc::CLD_EXITED => (status & 0xff) << 8,
        libc::CLD_DUMPED => status | 0x80,
        _ => status,
    })))
}
