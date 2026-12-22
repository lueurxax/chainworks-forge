use std::{sync::Arc, time::Duration};

use acp::{
    execution_root::resolve_execution_root,
    xcode_headless::{
        HeadlessPeer, HeadlessPeerFactory, HeadlessPreparationFailure, HeadlessWorkspaceController,
        WorkspaceOpenRequest,
    },
    xcode_headless_host::{HeadlessHostInspector, HostSnapshot, ServiceGeneration, TrustedProject},
    XcodeDispatchDecision, XcodeEffectJournal, XcodeJournalError, XcodeJournalResult,
};
use anyhow::Result;
use db::writer::DbWriter;
use domain::xcode_effect::{
    AttemptRevision, Completion, HistoricalResult, NormalizedIntent, StoredAttempt,
};
use engine::xcode_effect_journal::DbXcodeEffectJournal;
use serde_json::{json, Value};
use tokio::sync::{Mutex, Notify};
use uuid::Uuid;

fn read_args() -> Value {
    json!({"filePath": "Fixture/Sentinel.txt"})
}

fn read_rpc() -> Value {
    json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": "XcodeRead", "arguments": read_args()}})
}

#[derive(Default)]
struct Calls {
    failure_phase: Option<&'static str>,
    inspections: usize,
    restart_at_inspection: Option<usize>,
    connect_io_error: Option<i32>,
    connect_untrusted_error: bool,
    cold: bool,
    startup_error: bool,
    startup_installation_drift: bool,
    starts: usize,
    opens: usize,
    reads: Vec<Value>,
    error: bool,
    open_mapping: Option<Value>,
    pause: bool,
    schema_error: bool,
    initialized_peers: usize,
    workspace_contents: std::collections::HashMap<String, &'static str>,
    pause_init: bool,
    corrupt_read: bool,
    hide_opened: bool,
    pause_inspection: bool,
    pause_read: bool,
}

struct Apple {
    host: Mutex<HostSnapshot>,
    calls: Mutex<Calls>,
    sent: Notify,
    resume: Notify,
    pool: sqlx::PgPool,
}

#[async_trait::async_trait]
impl HeadlessHostInspector for Apple {
    async fn prepare_service_startup(
        &self,
    ) -> Result<Option<acp::xcode_headless_host::HeadlessServiceStartupPlan>> {
        let calls = self.calls.lock().await;
        if calls.failure_phase == Some("service_startup_plan") {
            return Err(fixture_phase_error("headless_status_unknown"));
        }
        Ok(if calls.cold {
            Some(acp::xcode_headless_host::HeadlessServiceStartupPlan::from_fixture_snapshot(
                &*self.host.lock().await,
            ))
        } else {
            None
        })
    }

    async fn start_service_after_fence(
        &self,
        _plan: acp::xcode_headless_host::HeadlessServiceStartupPlan,
    ) -> Result<()> {
        let held: i64 = sqlx::query_scalar("SELECT count(*) FROM xcode_project_holds")
            .fetch_one(&self.pool).await?;
        anyhow::ensure!(held == 1, "fixture_start_before_fence");
        let mut calls = self.calls.lock().await;
        calls.starts += 1;
        if calls.failure_phase == Some("service_startup") {
            return Err(fixture_phase_error("headless_service_launch_api_unavailable"));
        }
        anyhow::ensure!(!calls.startup_error, "fixture_start_response_lost");
        calls.cold = false;
        if calls.startup_installation_drift {
            self.host.lock().await.generation.developer_dir = "/Other/Xcode.app/Contents/Developer".into();
        }
        Ok(())
    }

    async fn inspect(&self) -> Result<HostSnapshot> {
        {
            let mut calls = self.calls.lock().await;
            calls.inspections += 1;
            if calls.restart_at_inspection == Some(calls.inspections) {
                self.host.lock().await.generation.start_usec += 1;
            }
            if matches!(
                (calls.failure_phase, calls.inspections),
                (Some("host_inspection"), 1)
                    | (Some("pre_open_validation"), 2)
                    | (Some("post_open_validation"), 3)
            ) {
                return Err(fixture_phase_error("headless_service_generation_changed"));
            }
        }
        anyhow::ensure!(!self.calls.lock().await.cold, "fixture_service_absent");
        if self.calls.lock().await.pause_inspection {
            self.sent.notify_one();
            self.resume.notified().await;
        }
        Ok(self.host.lock().await.clone())
    }
}

struct Peers(Arc<Apple>);
struct Peer(Arc<Apple>);
struct Trust;
struct Holds(sqlx::PgPool);

fn fixture_phase_error(code: &'static str) -> anyhow::Error {
    anyhow::anyhow!("Authorization: Bearer fixture-secret /private/customer/project").context(code)
}

struct FaultyJournal {
    inner: Arc<dyn XcodeEffectJournal>,
    fail_dispatch: bool,
    fail_complete: bool,
    commit_complete: bool,
}

#[async_trait::async_trait]
impl XcodeEffectJournal for FaultyJournal {
    async fn prepare(&self, intent: &NormalizedIntent) -> XcodeJournalResult<StoredAttempt> {
        self.inner.prepare(intent).await
    }
    async fn dispatch(&self, nonce: Uuid, digest: &str, revision: i64) -> XcodeJournalResult<XcodeDispatchDecision> {
        let decision = self.inner.dispatch(nonce, digest, revision).await?;
        if self.fail_dispatch { Err(XcodeJournalError::StorageUnavailable) } else { Ok(decision) }
    }
    async fn complete(&self, attempt: AttemptRevision, completion: &Completion) -> XcodeJournalResult<StoredAttempt> {
        if self.fail_complete {
            if self.commit_complete {
                self.inner.complete(attempt, completion).await?;
            }
            return Err(XcodeJournalError::StorageUnavailable);
        }
        self.inner.complete(attempt, completion).await
    }
    async fn cancel(&self, attempt: AttemptRevision, outcome: &HistoricalResult) -> XcodeJournalResult<StoredAttempt> {
        self.inner.cancel(attempt, outcome).await
    }
    async fn get(&self, attempt_id: Uuid) -> XcodeJournalResult<Option<StoredAttempt>> {
        self.inner.get(attempt_id).await
    }
}

#[async_trait::async_trait]
impl HeadlessPeerFactory for Peers {
    async fn connect(&self, _host: &HostSnapshot, _deadline: tokio::time::Instant) -> Result<Box<dyn HeadlessPeer>> {
        let calls = self.0.calls.lock().await;
        if let Some(code) = calls.connect_io_error {
            return Err(anyhow::Error::from(std::io::Error::from_raw_os_error(code))
                .context("fixture-secret path=/private/customer/project")
                .context("headless_bridge_spawn_failed"));
        }
        if calls.connect_untrusted_error {
            return Err(anyhow::anyhow!("fixture-secret".repeat(4096)));
        }
        if calls.failure_phase == Some("peer_connect") {
            return Err(fixture_phase_error("headless_bridge_missing"));
        }
        Ok(Box::new(Peer(self.0.clone())))
    }
}

#[async_trait::async_trait]
impl HeadlessPeer for Peer {
    async fn initialize(&mut self) -> Result<()> {
        if self.0.calls.lock().await.failure_phase == Some("peer_initialize") {
            return Err(fixture_phase_error("headless_bridge_eof"));
        }
        anyhow::ensure!(!self.0.calls.lock().await.schema_error, "fixture_schema_drift");
        if self.0.calls.lock().await.pause_init {
            self.0.sent.notify_one();
            self.0.resume.notified().await;
        }
        self.0.calls.lock().await.initialized_peers += 1;
        Ok(())
    }

    async fn open(&mut self, path: &str) -> Result<Value> {
        let held: i64 = sqlx::query_scalar("SELECT count(*) FROM xcode_project_holds")
            .fetch_one(&self.0.pool).await?;
        anyhow::ensure!(held == 1, "fixture_send_before_fence");
        let (error, mapping, pause) = {
            let mut calls = self.0.calls.lock().await;
            calls.opens += 1;
            let package = std::path::Path::new(path).file_stem().unwrap().to_str().unwrap();
            let id = if calls.workspace_contents.contains_key(package) { package } else { "workspace-fixture" };
            let mapping = calls.open_mapping.clone().unwrap_or_else(|| json!({"workspaceIdentifier": id, "workspacePath": path}));
            (calls.error, mapping, calls.pause)
        };
        self.0.sent.notify_one();
        if pause {
            self.0.resume.notified().await;
        }
        match self.0.calls.lock().await.failure_phase {
            Some("workspace_open") => return Err(fixture_phase_error("headless_bridge_eof")),
            Some("response_decode") => return Ok(json!({"isError": false, "structuredContent": {"secret": "fixture-secret"}})),
            Some("workspace_mapping") => return Ok(json!({"isError": false, "structuredContent": {"workspaceIdentifier": "workspace-fixture", "workspacePath": "/"}})),
            _ => {}
        }
        anyhow::ensure!(!error, "fixture_response_lost");
        if !self.0.calls.lock().await.hide_opened {
            let mut host = self.0.host.lock().await;
            if !host.open_projects.contains(&path.into()) {
                host.open_projects.push(path.into());
            }
        }
        Ok(json!({"isError": false, "structuredContent": mapping}))
    }

    async fn read(&mut self, arguments: Value) -> Result<Value> {
        let (corrupt, content) = {
            let mut calls = self.0.calls.lock().await;
            calls.reads.push(arguments.clone());
            let id = arguments["workspaceIdentifier"].as_str().unwrap();
            (calls.corrupt_read, calls.workspace_contents.get(id).copied().unwrap_or("known"))
        };
        if self.0.calls.lock().await.pause_read {
            self.0.sent.notify_one();
            self.0.resume.notified().await;
        }
        Ok(json!({"isError": false, "structuredContent": {
            "content": format!("1\t{content}"),
            "filePath": if corrupt { json!("Foreign/Secret.txt") } else { arguments["filePath"].clone() },
            "fileSize": content.len(), "totalLines": 1, "linesRead": 1, "startLine": 1
        }}))
    }
}

#[async_trait::async_trait]
impl acp::xcode_headless_runtime::HeadlessProjectTrust for Trust {
    async fn check(&self, _project: &TrustedProject) -> Result<String> {
        Ok("b".repeat(64))
    }
}

#[async_trait::async_trait]
impl acp::xcode_coordinator::ProjectHoldCheck for Holds {
    async fn is_held(&self, project: &domain::xcode_effect::ProjectKey) -> std::result::Result<bool, acp::xcode_coordinator::CoordinatorError> {
        engine::xcode_effect_journal::DbXcodeProjectHoldCheck(self.0.clone()).is_held(project).await
    }
}

struct Fixture {
    _dir: tempfile::TempDir,
    pool: sqlx::PgPool,
    writer: Arc<DbWriter>,
    journal: Arc<dyn XcodeEffectJournal>,
    apple: Arc<Apple>,
    controller: Arc<HeadlessWorkspaceController>,
    project: Arc<TrustedProject>,
    request: WorkspaceOpenRequest,
}

impl Fixture {
    async fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let package = dir.path().join("repo/Fixture.xcodeproj");
        std::fs::create_dir_all(&package).unwrap();
        std::fs::write(package.join("project.pbxproj"), "// fixture").unwrap();
        let root = resolve_execution_root(dir.path().join("repo").to_str().unwrap(), None, false, None).unwrap();
        let project = Arc::new(TrustedProject::resolve(root, None, acp::current_process_uid()).unwrap());
        let pool = crate::pg_fixture::open(&format!("{}", dir.path().join("db.sqlite").display())).await.unwrap();
        let writer = Arc::new(DbWriter::new(pool.clone()));
        let request = WorkspaceOpenRequest {
            run_id: Uuid::new_v4(),
            owner_lineage: "fixture-owner".into(),
            invocation_id: Uuid::new_v4(),
            operation_key: Uuid::new_v4(),
            permission_policy_digest: "a".repeat(64),
            trust_policy_id: "trusted_local_project_v1".into(),
            timeout: Duration::from_secs(10),
        };
        let journal = Arc::new(DbXcodeEffectJournal::new(pool.clone(), writer.clone(), request.run_id, request.owner_lineage.clone()));
        let apple = Arc::new(Apple {
            host: Mutex::new(HostSnapshot {
                generation: ServiceGeneration {
                    uid: acp::current_process_uid(),
                    pid: 42,
                    start_sec: 10,
                    start_usec: 1,
                    boot_id: "fixture-boot".into(),
                    developer_dir: "/fixture/Developer".into(),
                    executable: "/fixture/Xcode Service".into(),
                    bundle_id: "com.apple.dt.mcp-server".into(),
                    build: "fixture".into(),
                    xcode_build: "27A266a".into(),
                },
                operator_home: "/fixture/home".into(),
                account_name: "fixture".into(),
                darwin_tmpdir: "/fixture/tmp".into(),
                open_projects: vec![],
            }),
            calls: Mutex::new(Calls::default()),
            sent: Notify::new(),
            resume: Notify::new(),
            pool: pool.clone(),
        });
        let controller = Arc::new(HeadlessWorkspaceController::new(apple.clone(), Arc::new(Peers(apple.clone()))));
        Self { _dir: dir, pool, writer, journal, apple, controller, project, request }
    }

    fn next_request(&self) -> WorkspaceOpenRequest {
        let mut next = self.request.clone();
        next.invocation_id = Uuid::new_v4();
        next.operation_key = Uuid::new_v4();
        next
    }

    fn spawn_prepare(&self) -> tokio::task::JoinHandle<Result<acp::xcode_headless::PreparedWorkspace>> {
        let (controller, project, request, journal) = (
            self.controller.clone(), self.project.clone(), self.request.clone(), self.journal.clone(),
        );
        tokio::spawn(async move { controller.prepare(project, request, journal).await })
    }

    async fn prepare(&self) -> Result<acp::xcode_headless::PreparedWorkspace> {
        self.controller.prepare(self.project.clone(), self.request.clone(), self.journal.clone()).await
    }

    async fn prepare_reusing(&self, request: WorkspaceOpenRequest) -> Result<acp::xcode_headless::PreparedWorkspace> {
        self.controller.prepare_reusing_verified_mapping(self.project.clone(), request, self.journal.clone()).await
    }

    async fn prepare_new_key(&self, project: Arc<TrustedProject>) -> Result<acp::xcode_headless::PreparedWorkspace> {
        let mut request = self.request.clone();
        request.operation_key = Uuid::new_v4();
        self.controller.prepare(project, request, self.journal.clone()).await
    }

    async fn install_completion_reject_probe(&self) -> crate::pg_fixture::WriteProbe {
        crate::pg_fixture::WriteProbe::install(
            &self.pool, "publication_guards", "UPDATE",
            "NEW.relation='record_xcode_effect_attempts' AND ((NEW.facts->>'state') = 'succeeded')",
            "RAISE EXCEPTION 'fixture'",
        ).await.unwrap()
    }

    fn other_project(&self) -> Arc<TrustedProject> {
        let package = std::path::Path::new(&self.project.root().effective).join("Other.xcodeproj");
        std::fs::create_dir(&package).unwrap();
        std::fs::write(package.join("project.pbxproj"), "// another").unwrap();
        Arc::new(TrustedProject::resolve(self.project.root().clone(), Some("Other.xcodeproj"), 501).unwrap())
    }

    async fn assert_read_denied_without_io(&self, ws: &mut acp::xcode_headless::PreparedWorkspace) {
        assert!(ws.read(read_args()).await.is_err());
        assert!(self.apple.calls.lock().await.reads.is_empty());
    }

    async fn assert_unknown_hold_blocks_retry(&self) {
        assert_eq!((self.states().await, self.holds().await), (vec!["unknown".to_string()], 1));
        assert!(self.prepare().await.is_err());
        assert_eq!(self.apple.calls.lock().await.opens, 1);
    }

    fn runtime(&self) -> Arc<acp::xcode_headless_runtime::HeadlessRuntime> {
        use acp::xcode_coordinator::*;
        let coordinator = WorkspaceAccessCoordinator::new(
            CoordinatorLimits { queue_capacity: 8, queue_timeout: Duration::from_secs(1) },
            Arc::new(Holds(self.pool.clone())),
        ).unwrap();
        let authority = FixtureJournalAuthority::open(
            &self._dir.path().canonicalize().unwrap().join("authority"),
            &self._dir.path().join("db.sqlite"),
        ).unwrap();
        acp::xcode_headless_runtime::HeadlessRuntime::new_fixture(self.controller.clone(), coordinator, Arc::new(Trust), authority)
    }

    fn preparation_input(&self) -> acp::xcode_headless_runtime::HeadlessPreparationInput {
        acp::xcode_headless_runtime::HeadlessPreparationInput {
            run_id: self.request.run_id.into(),
            invocation_id: self.request.invocation_id.into(),
            owner_lineage: self.request.owner_lineage.clone(),
            root: self.project.root().clone(),
            project_selector: None,
            permission_policy: json!({"xcode_headless": {"read": true, "gates": []}}),
            timeout: Duration::from_secs(10),
        }
    }

    fn execution_request(&self) -> acp::ExecutionRequest {
        serde_json::from_value(json!({
            "run_id": self.request.run_id, "agent_execution_id": self.request.invocation_id,
            "stage_id": "s", "agent_id": "a", "provider": "fixture",
            "workspace_root": self.project.root().effective, "prompt": "read",
            "session_generation_id": "fixture-generation"
        })).unwrap()
    }

    async fn states(&self) -> Vec<String> {
        sqlx::query_scalar("SELECT state FROM xcode_effect_attempts ORDER BY sequence")
            .fetch_all(&self.pool).await.unwrap()
    }

    async fn holds(&self) -> i64 {
        pg_test_support::scalar!(&self.pool, "SELECT count(*) FROM xcode_project_holds")
    }

    async fn close(self) {
        self.controller.shutdown().await;
        self.writer.shutdown().await;
        self.pool.close().await;
    }
}

#[tokio::test]
async fn cold_start_fencing_unknown_and_installation_drift() {
    // Success path: cold start fenced with open and returns observed binding.
    let f = Fixture::new().await;
    f.apple.calls.lock().await.cold = true;
    let prepared = f.prepare_reusing(f.request.clone()).await.unwrap();
    let calls = f.apple.calls.lock().await;
    assert_eq!((calls.starts, calls.opens, prepared.host_snapshot().generation.pid), (1, 1, 42));
    drop(calls);
    assert_eq!((f.states().await, f.holds().await), (vec!["succeeded".to_string()], 0));
    drop(prepared);
    f.close().await;

    // Unknown start error and installation drift both hold without opening.
    for drift in [false, true] {
        let f = Fixture::new().await;
        {
            let mut calls = f.apple.calls.lock().await;
            calls.cold = true;
            calls.startup_error = !drift;
            calls.startup_installation_drift = drift;
        }
        assert!(f.prepare_reusing(f.request.clone()).await.is_err());
        if !drift {
            assert!(f.prepare_reusing(f.next_request()).await.is_err());
        }
        let calls = f.apple.calls.lock().await;
        assert_eq!((calls.starts, calls.opens), (1, 0));
        drop(calls);
        assert_eq!((f.states().await, f.holds().await), (vec!["unknown".to_string()], 1));
        f.close().await;
    }
}

#[tokio::test]
async fn preparation_failures_preserve_phase_without_raw_error_and_keep_unknown_holds() {
    for (phase, reason, source_code) in [
        ("service_startup", "unavailable", "headless_service_launch_api_unavailable"),
        ("service_startup_plan", "unavailable", "headless_status_unknown"),
        ("host_inspection", "host_changed", "headless_service_generation_changed"),
        ("peer_connect", "unavailable", "headless_bridge_missing"),
        ("peer_initialize", "unavailable", "headless_bridge_eof"),
        ("pre_open_validation", "host_changed", "headless_service_generation_changed"),
        ("workspace_open", "unavailable", "headless_bridge_eof"),
        ("response_decode", "contract_violation", "invalid_result"),
        ("workspace_mapping", "mapping_mismatch", "headless_workspace_mapping_mismatch"),
        ("post_open_validation", "host_changed", "headless_service_generation_changed"),
    ] {
        let f = Fixture::new().await;
        {
            let mut calls = f.apple.calls.lock().await;
            calls.cold = true;
            calls.failure_phase = Some(phase);
        }
        let error = f.prepare().await.err().expect("injected phase must fail");
        let diagnostic = format!("{error:#}");
        let failure = error.downcast_ref::<HeadlessPreparationFailure>().expect("typed failure");
        let serialized = serde_json::to_string(failure).unwrap();
        assert_eq!((failure.reason.as_str(), failure.source_code), (reason, Some(source_code)), "{phase}");
        assert!(serialized.len() <= 512, "unbounded diagnostic: {serialized}");
        assert!(diagnostic.contains(&format!("phase={phase}")), "lost {phase}: {diagnostic}");
        assert!(!diagnostic.contains("fixture-secret") && !diagnostic.contains("/private/customer"), "{diagnostic}");
        if phase == "service_startup_plan" {
            assert!(failure.effect_attempt_id.is_none() && f.states().await.is_empty() && f.holds().await == 0);
        } else {
            let recorded_attempt: String = pg_test_support::scalar!(&f.pool, "SELECT attempt_id FROM xcode_effect_attempts");
            assert_eq!(failure.effect_attempt_id.unwrap().to_string(), recorded_attempt);
            assert!(diagnostic.starts_with("headless_open_outcome_unknown"));
            assert_eq!((f.states().await, f.holds().await), (vec!["unknown".to_string()], 1), "{phase}");
        }
        f.close().await;
    }
}

#[tokio::test]
async fn preparation_diagnostics_and_warm_failures() {
    for io_error in [Some(libc::EACCES), None] {
        let f = Fixture::new().await;
        {
            let mut calls = f.apple.calls.lock().await;
            calls.connect_io_error = io_error;
            calls.connect_untrusted_error = io_error.is_none();
        }
        let error = f.prepare().await.err().unwrap();
        let failure = error.downcast_ref::<HeadlessPreparationFailure>().unwrap();
        assert_eq!(failure.phase.as_str(), "peer_connect");
        if io_error.is_some() {
            assert_eq!(
                (failure.reason.as_str(), failure.source_code, failure.io_error_kind, failure.raw_os_error),
                ("io", Some("headless_bridge_spawn_failed"), Some("permission_denied"), Some(libc::EACCES)),
            );
        } else {
            assert_eq!(
                (failure.reason.as_str(), failure.source_code, failure.io_error_kind, failure.raw_os_error),
                ("unavailable", None, None, None),
            );
        }
        let serialized = serde_json::to_string(failure).unwrap();
        assert!(serialized.len() <= 512 && !serialized.contains("fixture-secret") && !format!("{error:#}").contains("fixture-secret"));
        assert!(f.states().await.is_empty());
        f.close().await;
    }

    for phase in ["host_inspection", "peer_connect", "peer_initialize", "pre_open_validation"] {
        let f = Fixture::new().await;
        f.apple.calls.lock().await.failure_phase = Some(phase);
        let error = f.prepare().await.err().unwrap();
        let failure = error.downcast_ref::<HeadlessPreparationFailure>().unwrap();
        assert!(failure.phase.as_str() == phase && failure.effect_attempt_id.is_none());
        assert!(f.apple.calls.lock().await.opens == 0 && f.states().await.is_empty() && f.holds().await == 0);
        f.close().await;
    }
}

#[tokio::test]
async fn unknown_settlement_failure_retains_original_phase_and_protects_the_project() {
    for committed in [false, true] {
        let f = Fixture::new().await;
        {
            let mut calls = f.apple.calls.lock().await;
            calls.cold = true;
            calls.failure_phase = Some("service_startup");
        }
        let journal = Arc::new(FaultyJournal { inner: f.journal.clone(), fail_dispatch: false, fail_complete: true, commit_complete: committed });
        let error = f.controller.prepare(f.project.clone(), f.request.clone(), journal).await.err().unwrap();
        let failure = error.downcast_ref::<HeadlessPreparationFailure>().expect("settlement failure must retain phase");
        assert_eq!((failure.phase.as_str(), failure.source_code), ("service_startup", Some("headless_service_launch_api_unavailable")));
        assert!(failure.effect_attempt_id.is_some());
        assert_eq!(error.downcast_ref::<XcodeJournalError>(), Some(&XcodeJournalError::StorageUnavailable));
        assert_eq!((f.states().await, f.holds().await), (vec![if committed { "unknown" } else { "dispatched" }.to_string()], 1));
        assert!(f.controller.prepare(f.project.clone(), f.next_request(), f.journal.clone()).await.is_err());
        let calls = f.apple.calls.lock().await;
        assert_eq!((calls.starts, calls.opens), (1, 0));
        drop(calls);
        f.close().await;
    }
}

#[tokio::test]
async fn runtime_gate_commit_and_prompt_contracts() {
    use acp::XcodeShimDispatchAuthority;
    // Gate dispatch uses same authority/journal and never replays.
    let f = Fixture::new().await;
    let root = std::path::Path::new(&f.project.root().effective);
    std::fs::create_dir(root.join("scripts")).unwrap();
    std::fs::write(root.join("scripts/test-gate.sh"), "#!/bin/bash\nprintf x >> gate-count\nprintf fixture-output\n").unwrap();
    let runtime = f.runtime();
    let mut input = f.preparation_input();
    input.permission_policy["xcode_headless"]["gates"] = json!(["build"]);
    let prepared = runtime.prepare(input, f.journal.clone()).await.unwrap();
    let req = f.execution_request();
    runtime.commit(&prepared, &req).unwrap();
    let active = runtime.begin_prompt(&req).unwrap();
    let now = chrono::Utc::now().timestamp_millis();
    let peer = acp::XcodeShimProcessBinding {
        pid: std::process::id(), uid: acp::current_process_uid(), parent_pid: None,
        ancestor_pids: vec![], start_time_fingerprint: None, executable_fingerprint: None,
    };
    let gate = acp::XcodeShimDispatchRequest {
        agent_execution_id: req.agent_execution_id,
        grant: acp::XcodeShimDispatchGrant::new("fixture", "secret", "lease", peer.clone(), now - 1000, now + 60000),
        attempt: acp::XcodeShimDispatchAttempt {
            token_id: "fixture".into(), token_secret: "secret".into(), peer_process: peer, now_epoch_ms: now, active_prompt: true,
        },
        plan_input: acp::XcodeHostExecutorPlanInput {
            invoked_tool: "chainworks-test-gate".into(), args: vec!["build".into()],
            cwd: root.to_string_lossy().into_owned(), workspace_root: root.to_string_lossy().into_owned(),
            provider_env: Default::default(), simulator_candidates: vec![], toolchain_mapping_root: None,
        },
    };
    let key = Uuid::new_v4();
    let outcome = runtime.dispatch(req.agent_execution_id.unwrap(), key, gate.clone(), &acp::XcodeHostExecutorProcessConfig::default(), &acp::NoopXcodeRuntimeObservationSink).await.unwrap();
    assert_eq!((outcome.exit_status, outcome.process_output.unwrap().stdout.as_str()), (0, "fixture-output"));
    assert_eq!((f.states().await, f.holds().await), (vec!["succeeded".to_string(), "succeeded".to_string()], 0));
    assert!(runtime.dispatch(req.agent_execution_id.unwrap(), key, gate, &acp::XcodeHostExecutorProcessConfig::default(), &acp::NoopXcodeRuntimeObservationSink).await.is_err());
    assert_eq!(std::fs::read_to_string(root.join("gate-count")).unwrap(), "x");
    drop((active, prepared, runtime));
    f.close().await;

    // Commit and active-prompt lifecycle enforcement.
    let f = Fixture::new().await;
    let runtime = f.runtime();
    let prepared = runtime.prepare(f.preparation_input(), f.journal.clone()).await.unwrap();
    let req = f.execution_request();
    assert!(runtime.begin_prompt(&req).is_err());
    assert!(runtime.forward(req.agent_execution_id.unwrap(), read_rpc()).await.is_err());
    runtime.commit(&prepared, &req).unwrap();
    assert!(runtime.forward(req.agent_execution_id.unwrap(), read_rpc()).await.is_err());
    let active = runtime.begin_prompt(&req).unwrap();
    assert!(runtime.begin_prompt(&req).is_err());
    assert_eq!(runtime.forward(req.agent_execution_id.unwrap(), read_rpc()).await.unwrap()["result"]["structuredContent"]["content"], "1\tknown");
    drop(active);
    assert!(runtime.forward(req.agent_execution_id.unwrap(), read_rpc()).await.is_err());
    assert!(runtime.begin_prompt(&req).is_err());
    assert_eq!(f.apple.calls.lock().await.reads.len(), 1);
    drop((prepared, runtime));
    f.close().await;

    // Commit rejects foreign run, invocation, workspace root, and session generation.
    let f = Fixture::new().await;
    let runtime = f.runtime();
    let prepared = runtime.prepare(f.preparation_input(), f.journal.clone()).await.unwrap();
    let req = f.execution_request();
    let mut wrong_run = req.clone();
    wrong_run.run_id = domain::ids::RunId::new();
    let mut wrong_inv = req.clone();
    wrong_inv.agent_execution_id = Some(domain::ids::AgentExecutionId::new());
    let mut wrong_root = req.clone();
    wrong_root.workspace_root = f._dir.path().to_string_lossy().into_owned();
    for wrong in [wrong_run, wrong_inv, wrong_root] {
        assert!(runtime.commit(&prepared, &wrong).is_err());
    }
    runtime.commit(&prepared, &req).unwrap();
    let mut wrong_gen = req.clone();
    wrong_gen.session_generation_id = Some("foreign-generation".into());
    assert!(runtime.begin_prompt(&wrong_gen).is_err());
    drop(prepared);
    assert!(runtime.begin_prompt(&req).is_err());
    drop(runtime);
    f.close().await;
}

#[tokio::test]
async fn mapping_reuse_interleaved_reads_and_revalidation_contracts() {
    // Live mapping reuse without reopening.
    let f = Fixture::new().await;
    let first = f.prepare_reusing(f.request.clone()).await.unwrap();
    let second = f.prepare_reusing(f.next_request()).await.unwrap();
    assert_eq!(f.apple.calls.lock().await.opens, 1);
    assert_eq!((first.binding_digest(), first.alias()), (second.binding_digest(), second.alias()));
    assert_eq!(f.states().await, ["succeeded"]);
    drop((first, second));
    f.close().await;

    // Interleaved reads across two projects and reconnect without reopening.
    let f = Fixture::new().await;
    let _other = f.other_project();
    let projects = [("Fixture", "alpha"), ("Other", "beta")];
    f.apple.calls.lock().await.workspace_contents = projects.map(|(p, c)| (p.to_owned(), c)).into();
    let runtime = f.runtime();
    let mut initial_digests = Vec::new();
    for round in 0..2 {
        let mut invocations = Vec::new();
        for (index, (project, _)) in projects.iter().enumerate() {
            let mut input = f.preparation_input();
            input.project_selector = Some(format!("{project}.xcodeproj"));
            input.invocation_id = Uuid::new_v4().into();
            let mut req = f.execution_request();
            req.agent_execution_id = Some(input.invocation_id);
            let prepared = runtime.prepare(input, f.journal.clone()).await.unwrap();
            if round == 0 {
                initial_digests.push(prepared.binding_digest().to_owned());
            } else {
                assert_eq!(prepared.binding_digest(), initial_digests[index]);
            }
            runtime.commit(&prepared, &req).unwrap();
            let prompt = runtime.begin_prompt(&req).unwrap();
            invocations.push((req.agent_execution_id.unwrap(), prepared, prompt));
        }
        for index in [0, 1, 0] {
            let (id, prepared, _) = &invocations[index];
            let message = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {
                "name": "XcodeRead", "arguments": {"filePath": "Shared/Sentinel.txt",
                "workspaceIdentifier": format!("cw-workspace-{}", prepared.binding_digest())}
            }});
            assert_eq!(runtime.forward(*id, message).await.unwrap()["result"]["structuredContent"]["content"], format!("1\t{}", projects[index].1));
        }
    }
    assert_ne!(initial_digests[0], initial_digests[1]);
    f.apple.calls.lock().await.failure_phase = Some("peer_connect");
    let mut retry = f.preparation_input();
    retry.project_selector = Some("Fixture.xcodeproj".into());
    assert!(runtime.prepare(retry, f.journal.clone()).await.is_err());
    let calls = f.apple.calls.lock().await;
    assert_eq!((calls.initialized_peers, calls.opens, calls.reads.len()), (4, 2, 6));
    drop(calls);
    assert_eq!(f.states().await, ["succeeded", "succeeded"]);
    drop(runtime);
    f.close().await;

    // Revalidation observing close revokes cached mapping even after reopen.
    let f = Fixture::new().await;
    let mut first = f.prepare_reusing(f.request.clone()).await.unwrap();
    f.apple.host.lock().await.open_projects.clear();
    assert!(first.revalidate().await.is_err());
    f.apple.host.lock().await.open_projects.push(f.project.key().canonical_path.clone().into());
    assert!(f.prepare_reusing(f.next_request()).await.is_err());
    f.assert_read_denied_without_io(&mut first).await;
    assert_eq!(f.apple.calls.lock().await.opens, 1);
    drop(first);
    f.close().await;

    // Active invocation reads after preparation budget elapses.
    let f = Fixture::new().await;
    let runtime = f.runtime();
    let mut input = f.preparation_input();
    input.timeout = Duration::from_secs(3600);
    let prepared = runtime.prepare(input, f.journal.clone()).await.unwrap();
    let req = f.execution_request();
    runtime.commit(&prepared, &req).unwrap();
    let active = runtime.begin_prompt(&req).unwrap();
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(721)).await;
    tokio::time::resume();
    runtime.forward(req.agent_execution_id.unwrap(), read_rpc()).await.unwrap();
    let calls = f.apple.calls.lock().await;
    assert_eq!((calls.opens, calls.reads.len()), (1, 1));
    drop((calls, active, prepared, runtime));
    f.close().await;
}

#[tokio::test]
async fn open_fencing_mapping_and_journal_error_contracts() {
    // Exact open is fenced before scoped read and rejects foreign alias.
    let f = Fixture::new().await;
    let mut prepared = f.prepare().await.unwrap();
    assert_eq!((f.states().await, f.holds().await, prepared.binding_digest().len()), (vec!["succeeded".to_string()], 0, 64));
    assert_ne!(prepared.alias(), "workspace-fixture");
    assert_eq!(prepared.read(read_args()).await.unwrap()["content"], "1\tknown");
    let calls = f.apple.calls.lock().await;
    assert_eq!((calls.opens, calls.reads[0]["workspaceIdentifier"].as_str()), (1, Some("workspace-fixture")));
    drop(calls);
    assert!(prepared.read(json!({"filePath": "Fixture/Sentinel.txt", "workspaceIdentifier": "workspace-foreign"})).await.is_err());
    assert_eq!(f.apple.calls.lock().await.reads.len(), 1);
    drop(prepared);
    f.close().await;

    // Repeated terminal operation does not reopen.
    let f = Fixture::new().await;
    drop(f.prepare().await.unwrap());
    assert!(f.prepare().await.is_err());
    assert_eq!((f.apple.calls.lock().await.opens, f.states().await), (1, vec!["succeeded".to_string()]));
    f.close().await;

    // Lost open response preserves hold and blocks same and new keys.
    let f = Fixture::new().await;
    f.apple.calls.lock().await.error = true;
    assert!(f.prepare().await.is_err());
    f.assert_unknown_hold_blocks_retry().await;
    assert!(f.prepare_new_key(f.project.clone()).await.is_err());
    assert_eq!(f.apple.calls.lock().await.opens, 1);
    f.close().await;

    // Incorrect open mapping cannot create binding or clear hold.
    for missing in [false, true] {
        let f = Fixture::new().await;
        let mut mapping = json!({"workspaceIdentifier": "foreign-workspace-secret"});
        if !missing {
            mapping["workspacePath"] = json!(f._dir.path().canonicalize().unwrap().join("db.sqlite"));
        }
        f.apple.calls.lock().await.open_mapping = Some(mapping.clone());
        let error = f.prepare().await.err().unwrap();
        let failure = error.downcast_ref::<HeadlessPreparationFailure>().unwrap();
        assert_eq!(failure.phase.as_str(), if missing { "response_decode" } else { "workspace_mapping" });
        let saved = f.journal.get(failure.effect_attempt_id.unwrap()).await.unwrap().unwrap();
        let evidence = serde_json::to_string(&(failure, saved)).unwrap();
        assert!(!evidence.contains("foreign-workspace-secret"));
        if let Some(path) = mapping["workspacePath"].as_str() {
            assert!(!evidence.contains(path));
        }
        f.assert_unknown_hold_blocks_retry().await;
        f.close().await;
    }

    // Journal failure, incompatible schema, and unaccepted trust send no open.
    let f = Fixture::new().await;
    f.writer.shutdown().await;
    assert!(f.prepare().await.is_err());
    assert!(f.apple.calls.lock().await.opens == 0 && f.states().await.is_empty());
    f.close().await;

    let f = Fixture::new().await;
    f.apple.calls.lock().await.schema_error = true;
    assert!(f.prepare().await.is_err());
    f.apple.calls.lock().await.schema_error = false;
    let mut untrusted = f.request.clone();
    untrusted.trust_policy_id = "untrusted".into();
    assert!(f.controller.prepare(f.project.clone(), untrusted, f.journal.clone()).await.is_err());
    assert!(f.apple.calls.lock().await.opens == 0 && f.states().await.is_empty());
    f.close().await;
}

#[tokio::test]
async fn outcome_commit_and_dispatch_ack_failures_revoke_bindings() {
    // Outcome commit failure without preexisting binding.
    let f = Fixture::new().await;
    let _probe = f.install_completion_reject_probe().await;
    assert!(f.prepare().await.is_err());
    assert_eq!((f.states().await, f.holds().await), (vec!["dispatched".to_string()], 1));
    assert!(f.prepare().await.is_err());
    assert_eq!(f.apple.calls.lock().await.opens, 1);
    f.close().await;

    // Outcome commit failure revokes preexisting binding before releasing access.
    let f = Fixture::new().await;
    let mut first = f.prepare().await.unwrap();
    let _probe = f.install_completion_reject_probe().await;
    assert!(f.prepare_new_key(f.project.clone()).await.is_err());
    assert_eq!((f.states().await, f.holds().await, f.apple.calls.lock().await.opens), (vec!["succeeded".to_string(), "dispatched".to_string()], 1, 2));
    f.assert_read_denied_without_io(&mut first).await;
    drop(first);
    f.close().await;

    // Lost dispatch ack revokes preexisting binding without sending open.
    let f = Fixture::new().await;
    let mut first = f.prepare().await.unwrap();
    let mut request = f.request.clone();
    request.operation_key = Uuid::new_v4();
    let journal = Arc::new(FaultyJournal { inner: f.journal.clone(), fail_dispatch: true, fail_complete: false, commit_complete: false });
    assert!(f.controller.prepare(f.project.clone(), request, journal).await.is_err());
    assert_eq!((f.states().await, f.holds().await, f.apple.calls.lock().await.opens), (vec!["succeeded".to_string(), "dispatched".to_string()], 1, 1));
    f.assert_read_denied_without_io(&mut first).await;
    drop(first);
    f.close().await;
}

#[tokio::test]
async fn cancellation_timeout_and_capacity_contracts() {
    // Cancelled waiter after dispatch does not cancel outcome persistence.
    for response_lost in [false, true] {
        let f = Fixture::new().await;
        {
            let mut calls = f.apple.calls.lock().await;
            calls.pause = true;
            calls.error = response_lost;
        }
        let waiter = f.spawn_prepare();
        tokio::time::timeout(Duration::from_secs(10), f.apple.sent.notified()).await.unwrap();
        waiter.abort();
        assert!(waiter.await.is_err_and(|e| e.is_cancelled()));
        f.apple.resume.notify_one();
        f.controller.shutdown().await;
        if response_lost {
            assert_eq!((f.states().await, f.holds().await), (vec!["unknown".to_string()], 1));
            let reason: String = pg_test_support::scalar!(&f.pool, "SELECT uncertainty_reason FROM xcode_effect_attempts");
            assert_eq!(reason, "cancelled_after_dispatch");
            let successor = HeadlessWorkspaceController::new(f.apple.clone(), Arc::new(Peers(f.apple.clone())));
            f.apple.calls.lock().await.pause = false;
            assert!(successor.prepare(f.project.clone(), f.request.clone(), f.journal.clone()).await.is_err());
        } else {
            assert_eq!((f.states().await, f.holds().await), (vec!["succeeded".to_string()], 0));
        }
        assert_eq!(f.apple.calls.lock().await.opens, 1);
        f.close().await;
    }

    // Cancelled waiter before dispatch sends no open.
    let f = Fixture::new().await;
    f.apple.calls.lock().await.pause_init = true;
    let waiter = f.spawn_prepare();
    tokio::time::timeout(Duration::from_secs(10), f.apple.sent.notified()).await.unwrap();
    waiter.abort();
    assert!(waiter.await.is_err_and(|e| e.is_cancelled()));
    f.apple.resume.notify_one();
    f.controller.shutdown().await;
    assert!(f.apple.calls.lock().await.opens == 0 && f.holds().await == 0);
    f.close().await;

    // Timeout after dispatch is unknown and shutdown drains driver.
    let f = Fixture::new().await;
    f.apple.calls.lock().await.pause = true;
    let waiter = f.spawn_prepare();
    tokio::time::timeout(Duration::from_secs(10), f.apple.sent.notified()).await.unwrap();
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(11)).await;
    tokio::time::resume();
    let error = waiter.await.unwrap().err().unwrap();
    let failure = error.downcast_ref::<HeadlessPreparationFailure>().unwrap();
    assert_eq!((failure.phase.as_str(), failure.reason.as_str()), ("workspace_open", "timeout"));
    assert!(failure.effect_attempt_id.is_some());
    f.controller.shutdown().await;
    assert_eq!(f.apple.calls.lock().await.opens, 1);
    f.assert_unknown_hold_blocks_retry().await;
    f.close().await;

    // Excess waiters rejected immediately when capacity is full.
    let f = Fixture::new().await;
    f.apple.calls.lock().await.pause_init = true;
    let tasks: Vec<_> = (0..8).map(|_| f.spawn_prepare()).collect();
    tokio::time::timeout(Duration::from_secs(10), f.apple.sent.notified()).await.unwrap();
    for _ in 0..32 {
        tokio::task::yield_now().await;
    }
    let excess = tokio::time::timeout(Duration::from_millis(100), f.prepare()).await;
    assert!(excess.is_ok_and(|r| r.is_err()), "excess admission must reject without queueing");
    for task in tasks {
        task.abort();
        let _ = task.await;
    }
    f.apple.resume.notify_one();
    f.controller.shutdown().await;
    assert_eq!(f.apple.calls.lock().await.opens, 0);
    f.close().await;
}

#[tokio::test]
async fn drift_identity_and_shared_binding_revocation_contracts() {
    // Service restart or project disappearance prevents read and reopen.
    for restart in [false, true] {
        let f = Fixture::new().await;
        let mut prepared = f.prepare().await.unwrap();
        if restart {
            f.apple.host.lock().await.generation.start_usec += 1;
        } else {
            f.apple.host.lock().await.open_projects.clear();
        }
        f.assert_read_denied_without_io(&mut prepared).await;
        assert_eq!(f.apple.calls.lock().await.opens, 1);
        drop(prepared);
        f.close().await;
    }

    // Generation drift at each boundary stops dispatch.
    for (inspection, opens, reads, states, holds) in [
        (2, 0, 0, None, 0),
        (3, 0, 0, Some("unknown"), 1),
        (4, 1, 0, Some("unknown"), 1),
        (5, 1, 0, Some("succeeded"), 0),
        (6, 1, 1, Some("succeeded"), 0),
    ] {
        let f = Fixture::new().await;
        f.apple.calls.lock().await.restart_at_inspection = Some(inspection);
        let prepared = f.prepare().await;
        if inspection < 5 {
            assert!(prepared.is_err());
        } else {
            let mut ws = prepared.unwrap();
            assert!(ws.read(read_args()).await.is_err() && ws.read(read_args()).await.is_err());
        }
        let calls = f.apple.calls.lock().await;
        assert_eq!((calls.opens, calls.reads.len()), (opens, reads), "inspection {inspection}");
        drop(calls);
        assert_eq!(f.states().await, states.into_iter().collect::<Vec<_>>());
        assert_eq!(f.holds().await, holds);
        f.close().await;
    }

    // Changed filesystem identity and malformed read revoke binding.
    for replace in [false, true] {
        let f = Fixture::new().await;
        let mut prepared = f.prepare().await.unwrap();
        if replace {
            let path = std::path::Path::new(&f.project.key().canonical_path);
            std::fs::rename(path, path.with_extension("old")).unwrap();
            std::fs::create_dir(path).unwrap();
            std::fs::write(path.join("project.pbxproj"), "// replacement").unwrap();
        } else {
            f.apple.calls.lock().await.corrupt_read = true;
        }
        assert!(prepared.read(read_args()).await.is_err() && prepared.read(read_args()).await.is_err());
        let calls = f.apple.calls.lock().await;
        assert_eq!((calls.reads.len(), calls.opens), (usize::from(!replace), 1));
        drop((calls, prepared));
        f.close().await;
    }

    // Same generation cannot assign one workspace id to two projects, even when post-open status hides it.
    for hide_opened in [false, true] {
        let f = Fixture::new().await;
        let mut first = f.prepare().await.unwrap();
        let other = f.other_project();
        f.apple.calls.lock().await.hide_opened = hide_opened;
        assert!(f.prepare_new_key(other).await.is_err());
        assert_eq!(f.states().await, ["succeeded", "unknown"]);
        if !hide_opened {
            assert_eq!(f.holds().await, 1);
        }
        f.assert_read_denied_without_io(&mut first).await;
        drop(first);
        f.close().await;
    }

    // Observed close revokes every binding even after same-generation reopen.
    let f = Fixture::new().await;
    let mut first = f.prepare().await.unwrap();
    let mut second = f.prepare_new_key(f.project.clone()).await.unwrap();
    f.apple.host.lock().await.open_projects.clear();
    assert!(first.read(read_args()).await.is_err());
    f.apple.host.lock().await.open_projects.push(f.project.key().canonical_path.clone().into());
    f.assert_read_denied_without_io(&mut second).await;
    drop((first, second));
    f.close().await;
}

#[tokio::test]
async fn queued_and_in_flight_read_cancellation_and_budget_contracts() {
    // Cancelling queued read poisons only that binding.
    let f = Fixture::new().await;
    let mut first = f.prepare().await.unwrap();
    let mut second = f.prepare_new_key(f.project.clone()).await.unwrap();
    f.apple.sent.notified().await;
    f.apple.calls.lock().await.pause_inspection = true;
    let active = tokio::spawn(async move {
        let result = first.read(read_args()).await;
        (first, result)
    });
    tokio::time::timeout(Duration::from_secs(5), f.apple.sent.notified()).await.unwrap();
    assert!(tokio::time::timeout(Duration::from_millis(25), second.read(read_args())).await.is_err());
    f.apple.calls.lock().await.pause_inspection = false;
    f.apple.resume.notify_one();
    let (mut first, result) = active.await.unwrap();
    assert!(result.is_ok() && second.read(read_args()).await.is_err() && first.read(read_args()).await.is_ok());
    assert_eq!(f.apple.calls.lock().await.reads.len(), 2);
    drop((first, second));
    f.close().await;

    // Cancelling in-flight read revokes all shared bindings.
    for pause_inspection in [false, true] {
        let f = Fixture::new().await;
        let mut first = f.prepare().await.unwrap();
        let mut second = f.prepare_new_key(f.project.clone()).await.unwrap();
        {
            let mut calls = f.apple.calls.lock().await;
            calls.pause_read = !pause_inspection;
            calls.pause_inspection = pause_inspection;
        }
        assert!(tokio::time::timeout(Duration::from_millis(25), first.read(read_args())).await.is_err());
        let expected_reads = usize::from(!pause_inspection);
        assert_eq!(f.apple.calls.lock().await.reads.len(), expected_reads);
        {
            let mut calls = f.apple.calls.lock().await;
            calls.pause_read = false;
            calls.pause_inspection = false;
        }
        assert!(second.read(read_args()).await.is_err());
        assert_eq!(f.apple.calls.lock().await.reads.len(), expected_reads);
        drop((first, second));
        f.close().await;
    }

    // Long-lived binding still bounds individual read and revalidation operations.
    for revalidation in [false, true] {
        let f = Fixture::new().await;
        let mut workspace = f.controller.prepare_for_invocation(
            f.project.clone(), f.request.clone(), f.journal.clone(),
            tokio::time::Instant::now() + Duration::from_secs(3600),
        ).await.unwrap();
        f.apple.sent.notified().await;
        {
            let mut calls = f.apple.calls.lock().await;
            calls.pause_read = !revalidation;
            calls.pause_inspection = revalidation;
        }
        {
            let operation = async {
                if revalidation {
                    workspace.revalidate().await
                } else {
                    workspace.read(read_args()).await.map(|_| ())
                }
            };
            tokio::pin!(operation);
            tokio::select! {
                _ = f.apple.sent.notified() => {}
                _ = &mut operation => panic!("fixture operation should wait"),
            }
            tokio::time::pause();
            tokio::time::advance(Duration::from_secs(61)).await;
            let result = tokio::time::timeout(Duration::from_millis(1), &mut operation).await;
            tokio::time::resume();
            assert!(result.is_ok_and(|r| r.is_err()), "single operation exceeded its budget");
        }
        assert!(workspace.read(read_args()).await.is_err());
        drop(workspace);
        f.close().await;
    }
}

#[cfg(test)]
mod pg_fixture {
    include!(concat!(env!("CARGO_MANIFEST_DIR"), "/../db/src/test_postgres.rs"));
}
