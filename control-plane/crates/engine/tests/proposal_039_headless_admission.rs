//! CF-18/24 offline composition. Only the external host/peer are fixtures;
//! carry-forward, root selection, trust, admission, and effect persistence are real.
#![cfg(unix)]

#[path = "p039_fixture/repository.rs"]
#[allow(dead_code)]
mod repository;
#[path = "p039_fixture/successor.rs"]
mod successor;

use acp::{
    execution_root::resolve_execution_root,
    xcode_coordinator::{CoordinatorLimits, FixtureJournalAuthority, WorkspaceAccessCoordinator},
    xcode_headless::{HeadlessPeer, HeadlessPeerFactory, HeadlessWorkspaceController},
    xcode_headless_host::{HeadlessHostInspector, HostSnapshot, ServiceGeneration, TrustedProject},
    xcode_headless_runtime::{HeadlessPreparationInput, HeadlessProjectTrust, HeadlessRuntime},
    xcode_project_trust::ProjectTrustStore,
    ExecutionRequest, XcodeEffectJournal,
};
use anyhow::{ensure, Result};
use db::writer::DbWriter;
use domain::{
    execution_root::ExecutionRootKind,
    ids::{AgentExecutionId, RunId},
    run::Run,
};
use engine::{
    run_carry_forward::{
        preview::{self as preview_types, preview, InputReference, PreviewOutcome},
        read_verified_manifest,
    },
    xcode_effect_journal::{
        frozen_xcode_permission_policy, DbXcodeEffectJournal, DbXcodeProjectHoldCheck,
    },
};
use serde_json::{json, Value};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use tokio::sync::Mutex;
use uuid::Uuid;
use workflow::plan::ResolvedAgent;

const PROJECT: &str = "Fixture.xcodeproj";
const SENTINEL: &str = "Sentinel.txt";

#[derive(Default)]
struct Calls {
    inspections: usize,
    connections: usize,
    initializations: usize,
    opens: Vec<String>,
    reads: Vec<Value>,
    consent_denied: bool,
}
struct FixtureHost {
    snapshot: Mutex<HostSnapshot>,
    calls: Mutex<Calls>,
    pool: sqlx::PgPool,
}

#[async_trait::async_trait]
impl HeadlessHostInspector for FixtureHost {
    async fn inspect(&self) -> Result<HostSnapshot> {
        self.calls.lock().await.inspections += 1;
        Ok(self.snapshot.lock().await.clone())
    }
}

struct FixturePeers(Arc<FixtureHost>);
struct FixturePeer {
    host: Arc<FixtureHost>,
    opened: Option<PathBuf>,
}

#[async_trait::async_trait]
impl HeadlessPeerFactory for FixturePeers {
    async fn connect(
        &self,
        _: &HostSnapshot,
        _: tokio::time::Instant,
    ) -> Result<Box<dyn HeadlessPeer>> {
        self.0.calls.lock().await.connections += 1;
        Ok(Box::new(FixturePeer {
            host: self.0.clone(),
            opened: None,
        }))
    }
}

#[async_trait::async_trait]
impl HeadlessPeer for FixturePeer {
    async fn initialize(&mut self) -> Result<()> {
        let mut calls = self.host.calls.lock().await;
        calls.initializations += 1;
        // Inject an external denial; this does not simulate Apple's consent store.
        ensure!(!calls.consent_denied, "fixture_native_consent_required");
        Ok(())
    }

    async fn open(&mut self, path: &str) -> Result<Value> {
        self.host.calls.lock().await.opens.push(path.to_owned());
        let held: i64 =
            sqlx::query_scalar("SELECT count(*) FROM xcode_project_holds WHERE canonical_path=$1")
                .bind(path)
                .fetch_one(&self.host.pool)
                .await?;
        ensure!(held == 1, "fixture_open_without_exact_durable_fence");
        self.opened = Some(PathBuf::from(path));
        self.host
            .snapshot
            .lock()
            .await
            .open_projects
            .push(path.into());
        Ok(
            json!({"isError":false,"structuredContent":{"workspaceIdentifier":"successor-fixture","workspacePath":path}}),
        )
    }

    async fn read(&mut self, arguments: Value) -> Result<Value> {
        self.host.calls.lock().await.reads.push(arguments.clone());
        ensure!(
            arguments["workspaceIdentifier"] == "successor-fixture",
            "wrong_workspace"
        );
        ensure!(arguments["filePath"] == SENTINEL, "unexpected_fixture_read");
        let bytes = fs::read(
            self.opened
                .as_ref()
                .unwrap()
                .parent()
                .unwrap()
                .join(SENTINEL),
        )?;
        let text = std::str::from_utf8(&bytes)?.trim_end();
        Ok(
            json!({"isError":false,"structuredContent":{"content":format!("1\t{text}"),"filePath":SENTINEL,"fileSize":bytes.len(),"totalLines":1,"linesRead":1,"startLine":1}}),
        )
    }
}

struct Fixture {
    _temp: tempfile::TempDir,
    main: PathBuf,
    source: PathBuf,
    checkout: PathBuf,
    pool: sqlx::PgPool,
    writer: Arc<DbWriter>,
    run: Run,
    agent: ResolvedAgent,
    trust: Arc<ProjectTrustStore>,
    source_project: TrustedProject,
    successor_project: TrustedProject,
    source_grant: String,
    host: Arc<FixtureHost>,
    controller: Arc<HeadlessWorkspaceController>,
    runtime: Arc<HeadlessRuntime>,
    journal: Arc<dyn XcodeEffectJournal>,
}

impl Fixture {
    async fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path().canonicalize().unwrap();
        let (main, source, owned) = (
            base.join("main"),
            base.join("source"),
            base.join("operations"),
        );
        fs::create_dir(&main).unwrap();
        fs::create_dir(&owned).unwrap();
        let repo = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../..");
        repository::copy_tree(&repo.join("examples/agents"), &main.join("examples/agents"));
        fs::create_dir_all(main.join("examples/workflows")).unwrap();
        fs::copy(
            repo.join("examples/workflows/workflow.yaml"),
            main.join("examples/workflows/current.yaml"),
        )
        .unwrap();
        fs::create_dir(main.join(PROJECT)).unwrap();
        fs::write(
            main.join(PROJECT).join("project.pbxproj"),
            "// offline fixture\n",
        )
        .unwrap();
        fs::write(main.join(SENTINEL), "main checkout\n").unwrap();
        fs::write(main.join(".gitignore"), ".chainworks/\n").unwrap();
        repository::commit_fixture_base(&main, "fixture base");
        repository::git(
            &main,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "source",
                source.to_str().unwrap(),
            ],
        );
        fs::write(source.join(SENTINEL), "carried successor\n").unwrap();
        let src_root = resolve_execution_root(
            main.to_str().unwrap(),
            Some(source.to_str().unwrap()),
            false,
            Some("shared_implementation_worktree"),
        )
        .unwrap();
        let source_project =
            TrustedProject::resolve(src_root, Some(PROJECT), acp::current_process_uid()).unwrap();
        let trust = Arc::new(ProjectTrustStore::new(base.join("operator-trust")));
        let source_grant = trust.grant(&source_project, "source-operator").unwrap();
        let db_path = base.join("fixture.sqlite");
        let (pool, writer) = repository::open_pool(&db_path).await;
        let (source_run, idea) = (RunId::new(), Uuid::new_v4().to_string());
        let meta = source.join(format!(".chainworks/runs/{source_run}"));
        let seed = b"Bounded offline headless admission proof\n";
        let seed_path = meta.join("proposals/current/proposal.md");
        repository::write_mk(&seed_path, seed);
        let cat = source.join("examples/agents/agents.yaml");
        let plan = workflow::compiler::compile_for_new_run_v1(
            source
                .join("examples/workflows/current.yaml")
                .to_str()
                .unwrap(),
            cat.to_str().unwrap(),
        )
        .unwrap()
        .into_plan();
        let deliv_s = repository::delivery_json("headless-fixture", &main, &owned);
        let head = repository::git_head(&source);
        repository::seed_blocked_run(
            &pool,
            &idea,
            source_run,
            &main,
            &source,
            &meta,
            meta.to_str().unwrap(),
            &plan,
            &cat,
            &deliv_s,
            &head,
        )
        .await;
        let seed_id = Uuid::new_v4();
        repository::insert_artifact(
            &pool,
            seed_id,
            source_run,
            "historical",
            "fixture",
            "proposal_current",
            "proposal_current",
            &seed_path,
            seed,
        )
        .await;
        let PreviewOutcome::Page { prepared, .. } = preview(
            &pool,
            repository::preview_input(
                source_run,
                deliv_s,
                InputReference::Artifact { id: seed_id },
                None,
            ),
        )
        .await
        .unwrap() else {
            panic!("expected Page preview")
        };
        let op = successor::prepare(
            &pool,
            source_run,
            prepared,
            owned,
            "headless-test",
            "offline CF-18/24 fixture",
        )
        .await;
        assert_eq!(op.phase, "prepared", "{op:?}");
        let manifest = read_verified_manifest(&op).await.unwrap();
        assert_eq!(manifest.workspace.source_root, source);
        let checkout = manifest.workspace.checkout_root.clone();
        assert!(checkout != main && checkout != source);
        assert_eq!(
            fs::read(checkout.join(SENTINEL)).unwrap(),
            b"carried successor\n"
        );
        let run = successor::activate(&pool, &op, &manifest).await;
        assert_ne!(run.id, source_run);
        let b = manifest
            .target
            .plan
            .dynamic_candidate_bindings
            .iter()
            .find(|b| {
                b.enabled_for_proposal_review && b.agent_id == "proposal_reviewer_apple_architect"
            })
            .unwrap();
        let agent: ResolvedAgent = serde_json::from_str(&b.resolved_agent_snapshot_json).unwrap();
        let succ_root = resolve_execution_root(
            &run.workspace_root,
            run.worktree_root.as_deref(),
            agent.worktree_write_enabled,
            agent.worktree_strategy.as_deref(),
        )
        .unwrap();
        let successor_project =
            TrustedProject::resolve(succ_root, Some(PROJECT), acp::current_process_uid()).unwrap();
        let host = Arc::new(FixtureHost {
            snapshot: Mutex::new(HostSnapshot {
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
                operator_home: base.clone(),
                account_name: "fixture".into(),
                darwin_tmpdir: base.clone(),
                open_projects: vec![source.join(PROJECT), main.join(PROJECT)],
            }),
            calls: Mutex::new(Calls::default()),
            pool: pool.clone(),
        });
        let controller = Arc::new(HeadlessWorkspaceController::new(
            host.clone(),
            Arc::new(FixturePeers(host.clone())),
        ));
        let coord = WorkspaceAccessCoordinator::new(
            CoordinatorLimits {
                queue_capacity: 8,
                queue_timeout: Duration::from_secs(1),
            },
            Arc::new(DbXcodeProjectHoldCheck(pool.clone())),
        )
        .unwrap();
        // Bind only to this fixture's persistent PostgreSQL owner marker.
        let owner = db_path.with_extension("sqlite.postgresql").join("identity");
        let auth = FixtureJournalAuthority::open(&base.join("authority"), &owner).unwrap();
        let runtime = HeadlessRuntime::new_fixture(controller.clone(), coord, trust.clone(), auth);
        let journal = Arc::new(DbXcodeEffectJournal::new(
            pool.clone(),
            writer.clone(),
            run.id.inner(),
            "successor-first-task".into(),
        ));
        Self {
            _temp: temp,
            main,
            source,
            checkout,
            pool,
            writer,
            run,
            agent,
            trust,
            source_project,
            successor_project,
            source_grant,
            host,
            controller,
            runtime,
            journal,
        }
    }

    fn input(&self) -> HeadlessPreparationInput {
        HeadlessPreparationInput {
            run_id: self.run.id,
            invocation_id: AgentExecutionId::new(),
            owner_lineage: "successor-first-task".into(),
            root: resolve_execution_root(
                &self.run.workspace_root,
                self.run.worktree_root.as_deref(),
                self.agent.worktree_write_enabled,
                self.agent.worktree_strategy.as_deref(),
            )
            .unwrap(),
            project_selector: Some(PROJECT.into()),
            permission_policy: frozen_xcode_permission_policy(
                self.run.catalog_snapshot_json.as_deref(),
                self.agent.permission_profile.as_deref(),
            )
            .unwrap(),
            timeout: Duration::from_secs(10),
        }
    }

    fn request(&self, invocation: AgentExecutionId) -> ExecutionRequest {
        serde_json::from_value(json!({"run_id":self.run.id,"agent_execution_id":invocation,"stage_id":self.run.current_state,"agent_id":self.agent.agent_id,"provider":"fixture","workspace_root":self.run.workspace_root,"worktree_root":self.run.worktree_root,"worktree_write_enabled":self.agent.worktree_write_enabled,"worktree_strategy":self.agent.worktree_strategy,"prompt":"Read carried sentinel","session_generation_id":"successor-only-generation"})).unwrap()
    }

    async fn assert_no_open_or_effect(&self) {
        let calls = self.host.calls.lock().await;
        assert!(calls.opens.is_empty() && calls.reads.is_empty());
        drop(calls);
        let effects: i64 =
            pg_test_support::scalar!(&self.pool, "SELECT count(*) FROM xcode_effect_attempts");
        let holds: i64 =
            pg_test_support::scalar!(&self.pool, "SELECT count(*) FROM xcode_project_holds");
        assert_eq!(
            (effects, holds),
            (0, 0),
            "pre-dispatch refusal must not create an ambiguous effect"
        );
    }

    async fn close(self) {
        self.controller.shutdown().await;
        self.writer.shutdown().await;
        self.pool.close().await;
    }
}

#[tokio::test]
async fn cf24_carried_project_does_not_inherit_source_trust_or_open() {
    let f = Fixture::new().await;
    assert_eq!(
        f.trust.check(&f.source_project).await.unwrap(),
        f.source_grant
    );
    assert_ne!(f.successor_project.key(), f.source_project.key());
    assert!(f.trust.check(&f.successor_project).await.is_err());
    let err = f
        .runtime
        .prepare(f.input(), f.journal.clone())
        .await
        .err()
        .unwrap();
    assert_eq!(err.to_string(), "project_trust_required");
    f.assert_no_open_or_effect().await;
    let calls = f.host.calls.lock().await;
    assert_eq!(
        (calls.inspections, calls.connections, calls.initializations),
        (0, 0, 0)
    );
    drop(calls);
    assert!(f.trust.check(&f.successor_project).await.is_err());
    assert_eq!(
        f.trust.check(&f.source_project).await.unwrap(),
        f.source_grant
    );
    f.close().await;
}

#[tokio::test]
async fn cf24_native_consent_denial_holds_before_open_without_fallback() {
    let f = Fixture::new().await;
    f.trust
        .grant(&f.successor_project, "successor-operator")
        .unwrap();
    // boundary-no-op: the fixture exercises the existing redacted pre-dispatch failure.
    f.host.calls.lock().await.consent_denied = true;
    let input = f.input();
    let req = f.request(input.invocation_id);
    let err = f
        .runtime
        .prepare(input, f.journal.clone())
        .await
        .err()
        .unwrap();
    assert_eq!(
        err.to_string(),
        "headless_preparation_failed: phase=peer_initialize reason=unavailable"
    );
    assert!(f.runtime.begin_prompt(&req).is_err());
    f.assert_no_open_or_effect().await;
    let calls = f.host.calls.lock().await;
    assert_eq!(
        (calls.connections, calls.initializations),
        (1, 1),
        "no retry/fallback peer"
    );
    drop(calls);
    f.close().await;
}

#[tokio::test]
async fn cf18_exact_successor_grant_admits_carried_root_and_read_not_source_or_main() {
    let f = Fixture::new().await;
    let input = f.input();
    assert!(!f.agent.worktree_write_enabled && input.root.kind == ExecutionRootKind::Worktree);
    assert_eq!(Path::new(&input.root.effective), f.checkout);
    assert!(
        Path::new(&input.root.effective) != f.main && Path::new(&input.root.effective) != f.source
    );
    assert_eq!(
        Path::new(&f.successor_project.key().canonical_path),
        f.checkout.join(PROJECT)
    );
    let grant = f
        .trust
        .grant(&f.successor_project, "successor-operator")
        .unwrap();
    assert_ne!(grant, f.source_grant);
    assert_eq!(f.trust.check(&f.successor_project).await.unwrap(), grant);
    fs::write(f.source.join(SENTINEL), "historical source after carry\n").unwrap();
    let req = f.request(input.invocation_id);
    let prep = f.runtime.prepare(input, f.journal.clone()).await.unwrap();
    for wrong_root in [&f.source, &f.main] {
        let mut wrong = req.clone();
        wrong.worktree_root = Some(wrong_root.to_str().unwrap().into());
        assert!(
            f.runtime.commit(&prep, &wrong).is_err(),
            "foreign checkout rejected"
        );
    }
    f.runtime.commit(&prep, &req).unwrap();
    let active = f.runtime.begin_prompt(&req).unwrap();
    let read = json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"XcodeRead","arguments":{"filePath":SENTINEL}}});
    let resp = f
        .runtime
        .forward(req.agent_execution_id.unwrap(), read.clone())
        .await
        .unwrap();
    assert_eq!(
        resp["result"]["structuredContent"]["content"], "1\tcarried successor",
        "{resp:#}"
    );
    assert_eq!(
        f.host.calls.lock().await.opens,
        [f.checkout.join(PROJECT).to_str().unwrap()]
    );
    let intents: Vec<(String, String)> =
        sqlx::query_as("SELECT state,intent_json FROM xcode_effect_attempts ORDER BY sequence")
            .fetch_all(&f.pool)
            .await
            .unwrap();
    assert_eq!((intents.len(), &*intents[0].0), (1, "succeeded"));
    let intent: Value = serde_json::from_str(&intents[0].1).unwrap();
    assert_eq!(intent["run_id"], f.run.id.to_string());
    assert_eq!(
        intent["invocation_id"],
        req.agent_execution_id.unwrap().to_string()
    );
    assert_eq!(intent["operation"], "workspace_open");
    assert_eq!(
        intent["project_key"],
        serde_json::to_value(f.successor_project.key()).unwrap()
    );
    assert_eq!(
        pg_test_support::scalar!(i64; &f.pool, "SELECT count(*) FROM xcode_project_holds"),
        0
    );
    assert_eq!(
        f.trust.check(&f.source_project).await.unwrap(),
        f.source_grant
    );
    f.trust
        .revoke(&f.successor_project, "successor-operator")
        .unwrap();
    assert!(f
        .runtime
        .forward(req.agent_execution_id.unwrap(), read)
        .await
        .is_err());
    assert_eq!(f.host.calls.lock().await.reads.len(), 1);
    drop((active, prep));
    f.close().await;
}

#[tokio::test]
async fn cf18_missing_carried_checkout_never_falls_back_to_trusted_main() {
    let f = Fixture::new().await;
    let main_root = resolve_execution_root(f.main.to_str().unwrap(), None, false, None).unwrap();
    let main_proj =
        TrustedProject::resolve(main_root, Some(PROJECT), acp::current_process_uid()).unwrap();
    f.trust.grant(&main_proj, "main-operator").unwrap();
    f.trust
        .grant(&f.successor_project, "successor-operator")
        .unwrap();
    let stale_input = f.input();
    assert!(resolve_execution_root(
        &f.run.workspace_root,
        None,
        f.agent.worktree_write_enabled,
        f.agent.worktree_strategy.as_deref()
    )
    .unwrap_err()
    .to_string()
    .contains("missing_required_worktree"));
    fs::rename(&f.checkout, f.checkout.with_extension("unavailable")).unwrap();
    assert!(resolve_execution_root(
        &f.run.workspace_root,
        f.run.worktree_root.as_deref(),
        f.agent.worktree_write_enabled,
        f.agent.worktree_strategy.as_deref()
    )
    .is_err());
    assert!(
        f.runtime
            .prepare(stale_input, f.journal.clone())
            .await
            .is_err(),
        "missing successor rejected"
    );
    f.assert_no_open_or_effect().await;
    let calls = f.host.calls.lock().await;
    assert_eq!((calls.inspections, calls.connections), (0, 0));
    drop(calls);
    f.close().await;
}
