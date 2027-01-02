//! Every agent process that was sent a prompt is followed to the end of its
//! process group, whichever way its session ends. A closed session asks its
//! agent to leave, ends its input, and waits for the whole group.
#![cfg(unix)]

#[path = "../../domain/test-support/records.rs"]
mod test_records;
#[path = "../test-support/request.rs"]
mod test_requests;

use acp::adapters::{AcpAdapter, AcpLaunchSpec, AcpSessionNewSpec, LaunchResourceGuard};
use acp::{
    AcpPromptProgressSink, AcpPromptProgressUpdate, AcpProviderEnd, AcpProviderExit,
    AcpRuntimeManager, ExecutionRequest,
};
use anyhow::Result;
use std::path::{Path, PathBuf};
use std::sync::{atomic::{AtomicUsize, Ordering}, Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::time::timeout;

const GENERATION: &str = "generation";
const SESSION: &str = "provider-session";

/// argv: behaviour, directory. The agent serves ACP until its input ends or its
/// behaviour ends it.
const AGENT: &str = r#"import json, os, pathlib, select, signal, subprocess, sys, time
mode, root = sys.argv[1], pathlib.Path(sys.argv[2])
if mode == 'stubborn':
    signal.signal(signal.SIGTERM, signal.SIG_IGN)
for line in sys.stdin:
    msg = json.loads(line)
    method, result = msg.get('method'), {}
    if method == 'initialize':
        result = {'protocolVersion': 1, 'agentCapabilities': {}}
    elif method == 'session/new':
        result = {'sessionId': 'provider-session'}
    elif method == 'session/prompt':
        if mode == 'working':
            (root / 'prompted').write_text('')
            time.sleep(60)
        if mode in ('leftover', 'lingering', 'crashing'):
            child = subprocess.Popen(['/bin/sleep', '1.5' if mode == 'lingering' else '60'], stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
            (root / 'leftover').write_text(str(child.pid))
        if mode == 'crashing':
            sys.exit(1)
        result = {'stopReason': 'end_turn'}
    elif method == 'session/close':
        if mode == 'mute':
            continue
        if mode == 'orderly':
            time.sleep(0.3)
            if select.select([sys.stdin], [], [], 0)[0]:
                time.sleep(60)
    if 'id' in msg:
        print(json.dumps({'jsonrpc': '2.0', 'id': msg['id'], 'result': result}), flush=True)
    if method == 'session/prompt' and mode == 'one-turn':
        break
if mode in ('stubborn', 'slow'):
    time.sleep(60 if mode == 'stubborn' else 1)
"#;

struct Agent {
    mode: &'static str,
    root: PathBuf,
}

#[async_trait::async_trait]
impl AcpAdapter for Agent {
    fn provider_name(&self) -> &str {
        "claude"
    }
    fn prepare_launch_spec(&self, _: &ExecutionRequest, _: &mut LaunchResourceGuard) -> Result<AcpLaunchSpec> {
        Ok(AcpLaunchSpec::new("/usr/bin/python3")
            .with_arg("-c").with_arg(AGENT).with_arg(self.mode).with_arg(self.root.to_string_lossy()))
    }
    fn prepare_session_new_spec(&self, _: &ExecutionRequest) -> Result<AcpSessionNewSpec> {
        Ok(AcpSessionNewSpec::new("fixture", "default"))
    }
}

#[derive(Default)]
struct Sink {
    bound: Mutex<Vec<(String, Option<u32>)>>,
    exits: Mutex<Vec<AcpProviderExit>>,
    refusals: AtomicUsize,
}

#[async_trait::async_trait]
impl AcpPromptProgressSink for Sink {
    async fn prepare_prompt(&self, _: &ExecutionRequest, session: &str, process: Option<u32>) -> Result<()> {
        self.bound.lock().unwrap().push((session.into(), process));
        Ok(())
    }
    async fn record_acp_prompt_progress(&self, _: AcpPromptProgressUpdate) -> Result<()> {
        Ok(())
    }
    async fn record_provider_exit(&self, exit: AcpProviderExit) -> Result<()> {
        let refused = self.refusals.fetch_update(Ordering::SeqCst, Ordering::SeqCst, |left| left.checked_sub(1));
        anyhow::ensure!(refused.is_err(), "storage is paused");
        self.exits.lock().unwrap().push(exit);
        Ok(())
    }
}

struct Runtime {
    root: tempfile::TempDir,
    manager: Arc<AcpRuntimeManager>,
    sink: Arc<Sink>,
    request: ExecutionRequest,
}

impl Runtime {
    fn new(mode: &'static str) -> Self {
        let root = tempfile::tempdir().unwrap();
        let adapter = Agent { mode, root: root.path().to_path_buf() };
        // Keep session evidence out of the user's application support.
        std::env::set_var("CHAINWORKS_SESSION_STORE_ROOT", std::env::temp_dir().join("chainworks-provider-exit"));
        let manager = Arc::new(AcpRuntimeManager::new_with_adapters(vec![Arc::new(adapter)]));
        let sink = Arc::new(Sink::default());
        manager.set_prompt_progress_sink(sink.clone());
        let request = ExecutionRequest {
            provider: "claude".into(),
            workspace_root: root.path().to_string_lossy().into_owned(),
            prompt: "work".into(),
            keep_session_alive: true,
            session_generation_id: Some(GENERATION.into()),
            ..test_requests::execution_request()
        };
        Self { root, manager, sink, request }
    }

    /// An agent that finished its turn and stays available for the next one.
    async fn idle(mode: &'static str) -> (Self, u32) {
        let runtime = Self::new(mode);
        runtime.manager.start_session(runtime.request.clone()).await.unwrap();
        let process = runtime.process();
        (runtime, process)
    }

    fn leftover(&self) -> u32 {
        std::fs::read_to_string(self.file("leftover")).unwrap().parse().unwrap()
    }

    fn process(&self) -> u32 {
        let bound = self.sink.bound.lock().unwrap();
        assert_eq!(bound.len(), 1, "{bound:?}");
        assert_eq!(bound[0].0, SESSION);
        bound[0].1.expect("a prompt is bound to its agent process")
    }

    async fn ended(&self, process: u32, ends: &[AcpProviderEnd]) {
        let recorded = timeout(Duration::from_secs(12), async {
            while self.sink.exits.lock().unwrap().is_empty() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        });
        recorded.await.expect("the exit of the agent must be recorded");
        let exits = self.sink.exits.lock().unwrap().clone();
        let end = exits[0].end;
        assert!(ends.contains(&end), "{end:?}");
        let expected = AcpProviderExit {
            run_id: self.request.run_id, provider_session_id: SESSION.into(), process_id: process, end,
        };
        assert_eq!(exits, [expected]);
        assert!(!alive(process), "the recorded process is still there");
    }

    fn file(&self, name: &str) -> PathBuf {
        self.root.path().join(name)
    }
}

fn alive(process: u32) -> bool {
    unsafe { libc::kill(process as i32, 0) == 0 }
}

async fn appears(path: &Path) {
    timeout(Duration::from_secs(10), async {
        while !path.is_file() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("{} must appear", path.display()));
}

#[tokio::test]
async fn a_closed_session_has_recorded_its_exit_when_close_returns() {
    let (runtime, process) = Runtime::idle("polite").await;
    assert!(runtime.sink.exits.lock().unwrap().is_empty(), "an idle agent has not exited");
    runtime.manager.close_session(GENERATION).await.unwrap();
    assert_eq!(runtime.sink.exits.lock().unwrap().len(), 1);
    runtime.ended(process, &[AcpProviderEnd::Closed]).await;
}

#[tokio::test]
async fn an_agent_that_ignores_the_close_is_recorded_as_killed() {
    let (runtime, process) = Runtime::idle("stubborn").await;
    runtime.manager.close_session(GENERATION).await.unwrap();
    runtime.ended(process, &[AcpProviderEnd::Killed]).await;
}

#[tokio::test]
async fn an_agent_that_leaves_on_its_own_is_recorded_without_a_question() {
    let (runtime, process) = Runtime::idle("one-turn").await;
    runtime.ended(process, &[AcpProviderEnd::SelfExit]).await;
}

/// The executor gives a close two seconds and then abandons it.
#[tokio::test]
async fn an_abandoned_close_still_records_the_exit() {
    let (runtime, process) = Runtime::idle("stubborn").await;
    let close = timeout(Duration::from_millis(200), runtime.manager.close_session(GENERATION));
    assert!(close.await.is_err(), "a stubborn agent must outlive the wait");
    runtime.ended(process, &[AcpProviderEnd::Killed]).await;
}

#[tokio::test]
async fn an_interrupted_idle_session_is_recorded() {
    let (runtime, process) = Runtime::idle("polite").await;
    runtime.manager.request_close_session(GENERATION).await.unwrap();
    runtime.ended(process, &[AcpProviderEnd::Killed]).await;
}

#[tokio::test]
async fn an_agent_interrupted_at_work_is_recorded() {
    let runtime = Runtime::new("working");
    let (manager, request) = (runtime.manager.clone(), runtime.request.clone());
    let work = tokio::spawn(async move { manager.start_session(request).await });
    appears(&runtime.file("prompted")).await;
    let process = runtime.process();
    assert!(runtime.manager.idle_provider_sessions().await.is_empty(), "the agent is at work");
    work.abort();
    assert!(work.await.unwrap_err().is_cancelled());
    assert!(runtime.manager.idle_provider_sessions().await.is_empty(), "the agent did not notice that nobody waits");
    assert_eq!(runtime.manager.close_all_sessions().await, 1);
    runtime.ended(process, &[AcpProviderEnd::Killed]).await;
}

#[tokio::test]
async fn an_agent_that_crashes_at_work_is_recorded() {
    let runtime = Runtime::new("crashing");
    runtime.manager.start_session(runtime.request.clone()).await.unwrap_err();
    // The failed prompt closes the session, which can come before the exit.
    assert!(!alive(runtime.leftover()), "a command outlived the session of its agent");
    runtime.ended(runtime.process(), &[AcpProviderEnd::SelfExit, AcpProviderEnd::Closed]).await;
}

/// The Codex adapter hangs if its input ends before it answered the close.
#[tokio::test]
async fn the_input_of_an_agent_ends_after_it_answered_the_close() {
    let (runtime, process) = Runtime::idle("orderly").await;
    let started = Instant::now();
    runtime.manager.close_session(GENERATION).await.unwrap();
    assert!(started.elapsed() < Duration::from_secs(3), "{:?}", started.elapsed());
    runtime.ended(process, &[AcpProviderEnd::Closed]).await;
}

#[tokio::test]
async fn an_agent_that_does_not_answer_the_close_still_leaves_by_itself() {
    let (runtime, process) = Runtime::idle("mute").await;
    runtime.manager.close_session(GENERATION).await.unwrap();
    runtime.ended(process, &[AcpProviderEnd::Closed]).await;
}

/// Claude itself outlives its adapter by seconds and can still write to the
/// work directory, so the next agent has to wait for it.
#[tokio::test]
async fn a_close_waits_for_the_whole_group() {
    let (runtime, process) = Runtime::idle("lingering").await;
    let leftover = runtime.leftover();
    runtime.manager.close_session(GENERATION).await.unwrap();
    assert!(!alive(leftover), "the close returned before the group was gone");
    assert_eq!(runtime.sink.exits.lock().unwrap().len(), 1);
    runtime.ended(process, &[AcpProviderEnd::Closed]).await;
}

#[tokio::test]
async fn a_command_that_does_not_leave_ends_with_its_session() {
    let (runtime, process) = Runtime::idle("leftover").await;
    let leftover = runtime.leftover();
    let (manager, sink) = (runtime.manager.clone(), runtime.sink.clone());
    let close = tokio::spawn(async move { manager.close_session(GENERATION).await });
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert!(alive(leftover), "a command first gets time to finish");
    assert!(sink.exits.lock().unwrap().is_empty(), "the command still runs");
    close.await.unwrap().unwrap();
    assert!(!alive(leftover));
    runtime.ended(process, &[AcpProviderEnd::Closed]).await;
}

#[tokio::test]
async fn an_abandoned_close_does_not_leave_a_command_behind() {
    let (runtime, process) = Runtime::idle("leftover").await;
    let leftover = runtime.leftover();
    let close = timeout(Duration::from_secs(1), runtime.manager.close_session(GENERATION));
    assert!(close.await.is_err(), "the command must outlive the wait");
    runtime.ended(process, &[AcpProviderEnd::Closed]).await;
    assert!(!alive(leftover));
}

/// The daemon gives all of its sessions five seconds together.
#[tokio::test]
async fn sessions_leave_at_the_same_time() {
    let (runtime, _) = Runtime::idle("slow").await;
    for generation in ["second", "third", "fourth"] {
        let request = ExecutionRequest { session_generation_id: Some(generation.into()), ..runtime.request.clone() };
        runtime.manager.start_session(request).await.unwrap();
    }
    let started = Instant::now();
    assert_eq!(runtime.manager.close_all_sessions().await, 4);
    assert!(started.elapsed() < Duration::from_secs(3), "{:?}", started.elapsed());
    assert_eq!(runtime.sink.exits.lock().unwrap().len(), 4);
}

#[tokio::test]
async fn a_record_refused_by_the_storage_is_repeated() {
    let (runtime, process) = Runtime::idle("polite").await;
    runtime.sink.refusals.store(1, Ordering::SeqCst);
    runtime.manager.close_session(GENERATION).await.unwrap();
    runtime.ended(process, &[AcpProviderEnd::Closed]).await;
}

#[tokio::test]
async fn idle_sessions_are_listed_until_they_close() {
    let (runtime, _) = Runtime::idle("polite").await;
    assert_eq!(runtime.manager.idle_provider_sessions().await, [(GENERATION.into(), SESSION.into())].into());
    runtime.manager.close_session(GENERATION).await.unwrap();
    assert!(runtime.manager.idle_provider_sessions().await.is_empty());
}
