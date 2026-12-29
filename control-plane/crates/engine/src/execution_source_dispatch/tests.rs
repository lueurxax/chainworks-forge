use super::*;
use domain::ids::{AgentExecutionId, RunId, StageExecutionId};
use serde_json::json;

fn frozen(profile: Value) -> Result<(RunPlan, ExecutionFacts, ExecutionRequest)> {
    let workflow = json!({"schema_version":1,"workflow":{"id":"load","name":"Load","execution":{"artifact_transport":"versioned_api"}},
        "initial_state":"work","states":{"work":{"label":"Work","owner":"alpha","run":{"parallel":[{"agent":"alpha","task":"publish","inputs":[],"outputs":["history"]}]},
        "transitions":[{"to":"end","when":"true"}]},"end":{"type":"end","label":"End","owner":"alpha"}}});
    let catalog = json!({"schema_version":1,"agents":[{"id":"alpha","backend_profile":"alpha","permission_profile":profile},
            {"id":"lead","backend_profile":"alpha","system_role":"lead","permission_profile":"LOCAL","lead_resolution_contract":"LeadResolutionContract"}],
        "contracts":{"LeadResolutionContract":{"format":"json"}},
        "artifacts":{"history":"history.md"},"permission_profiles":{"LOCAL":{"filesystem":{"read":[],"write":[]}}},
        "backend_profiles":{"alpha":{"provider":"claude","mcp":[]}}});
    let plan = workflow::compiler::compile_from_snapshot_json(
        &workflow.to_string(),
        &catalog.to_string(),
        ".",
    )?;
    let run = RunId::new();
    let stage = StageExecutionId::new().to_string();
    let agent = AgentExecutionId::new();
    let mut req: ExecutionRequest = serde_json::from_value(
        json!({"run_id":run,"stage_id":"work","stage_execution_id":stage,"agent_id":"alpha",
        "agent_execution_id":agent,"provider":"claude","model":null,"effort":null,"owner_id":stage,"session_generation_id":"generation",
        "workspace_root":"unused","prompt":"publish","keep_session_alive":true}),
    )?;
    req.input_manifest = Some(acp::input_context::InputManifest::from_workflow_records(
        run,
        vec![],
    ));
    let facts = ExecutionFacts {
        approval_granted: false,
        run_id: run,
        idea_id: "idea".into(),
        stage_execution_id: stage,
        stage_id: "work".into(),
        agent_execution_id: agent.to_string(),
        agent_id: "alpha".into(),
        provider: "claude".into(),
        work_item_id: "item".into(),
        attempt_count: 1,
        claimed_at: "now".into(),
        session_generation_id: Some("generation".into()),
        generation: 0,
        task_name: "publish".into(),
        task_inputs: vec![],
        allowed_outputs: BTreeSet::from(["history".into()]),
        visible_inputs: BTreeMap::new(),
        workflow_sha256: plan.workflow_snapshot_hash.clone(),
        catalog_sha256: plan.catalog_snapshot_hash.clone(),
        task_payload_sha256: "unused".into(),
    };
    Ok((plan, facts, req))
}

#[test]
fn fresh_api_only_frozen_binding_rejects_queue_and_request_drift() -> Result<()> {
    for profile in [Value::Null, json!("LOCAL")] {
        let (mut plan, mut facts, mut req) = frozen(profile)?;
        validate_binding(&plan, &facts, &req)?;
        req.worktree_write_enabled = true;
        assert!(validate_binding(&plan, &facts, &req).is_err());
        req.worktree_write_enabled = false;
        facts.allowed_outputs.insert("unplanned".into());
        assert!(validate_binding(&plan, &facts, &req).is_err());
        facts.allowed_outputs.remove("unplanned");
        facts.task_inputs.push("foreign".into());
        assert!(validate_binding(&plan, &facts, &req).is_err());
        facts.task_inputs.clear();
        plan.states.get_mut("work").unwrap().tasks[0]
            .agent
            .requires_xcode_host_execution = true;
        assert!(validate_binding(&plan, &facts, &req).is_err());
    }
    Ok(())
}

async fn seeded_claim(url: &str) -> Result<(PgPool, RunPlan, ExecutionRequest, Value)> {
    let (plan, facts, req) = frozen(json!("LOCAL"))?;
    let pool = crate::pg_fixture::open(url).await?;
    db::writer::register_shared_writer(&pool, Arc::new(db::writer::DbWriter::new(pool.clone())))
        .await?;
    let idea = domain::ids::IdeaId::new().to_string();
    let run = req.run_id.to_string();
    let stage = &facts.stage_execution_id;
    let execution = &facts.agent_execution_id;
    sqlx::query("INSERT INTO ideas(id,title,body,created_at) VALUES($1,'test','test','now')")
        .bind(&idea)
        .execute(&pool)
        .await?;
    sqlx::query("INSERT INTO runs(id,idea_id,status,workflow_id,workflow_title,workspace_root,artifact_root,started_at,current_state,workflow_snapshot_json,workflow_snapshot_hash,catalog_snapshot_json,catalog_snapshot_hash)
        VALUES($1,$2,'running','load','Load','unused','unused','now','work',$3,$4,$5,$6)")
        .bind(&run).bind(&idea).bind(&plan.workflow_snapshot_json).bind(&plan.workflow_snapshot_hash)
        .bind(&plan.catalog_snapshot_json).bind(&plan.catalog_snapshot_hash).execute(&pool).await?;
    sqlx::query("INSERT INTO stage_executions(id,run_id,stage_id,label,status,started_at) VALUES($1,$2,'work','Work','running','now')")
        .bind(stage).bind(&run).execute(&pool).await?;
    sqlx::query("INSERT INTO agent_executions(id,stage_execution_id,owner_id,agent_id,provider,status,started_at,session_generation_id)
        VALUES($1,$2,$3,'alpha','claude','running','now','generation')")
        .bind(execution).bind(stage).bind(stage).execute(&pool).await?;
    let payload = json!({"task_name":"publish","stage_execution_id":stage,"agent_id":"alpha","task_inputs":[],"task_outputs":["history"],
        "workflow_output_generation":0,"workflow_output_execution":execution,"workflow_data_plane":"forge_api_v1",
        "run_id":run, "stage_id":"work",
        "p058_claimed":{
            "agent_execution_id":execution, "session_generation_id":"generation",
            "session_policy_decision":{"generation":{"id":"generation"}},
            "artifact_claim_key":{"run_id":run,"stage_execution_id":stage,"owner_kind":"stage_execution",
                "owner_id":stage,"agent_execution_id":execution,"source_work_item_id":"item"}
        }});
    sqlx::query("INSERT INTO work_items(id,kind,payload_json,status,run_id,stage_id,created_at,scheduled_at,attempt_count) VALUES('item','invoke_agent',$1,'running',$2,'work',$3,$3,1)")
        .bind(payload.to_string()).bind(&run).bind(chrono::Utc::now().to_rfc3339()).execute(&pool).await?;
    sqlx::query("INSERT INTO artifact_source_generation_claims(run_id,owner_id,stage_execution_id,agent_execution_id,source_work_item_id,current_session_generation_id,created_at,updated_at)
        VALUES($1,$2,$2,$3,'item','generation','now','now')")
        .bind(&run).bind(stage).bind(execution).execute(&pool).await?;
    Ok((pool, plan, req, payload))
}

#[tokio::test]
async fn early_authorization_requires_active_claim_without_reserving_workspace_or_releasing_bytes(
) -> Result<()> {
    let (pool, plan, req, payload) = seeded_claim("").await?;
    let run = req.run_id.to_string();
    preauthorize(&pool, &plan, "item", 0, &req, &payload).await?;
    // A restart may carry a verified immutable private draft into host settlement.
    // It must not be added to the broker's authorized sources.
    let mut restoring = req.clone();
    restoring.input_manifest = Some(acp::input_context::InputManifest::from_workflow_records(
        req.run_id,
        vec![acp::input_context::WorkflowInput {
            name: "retained_draft/history".into(),
            generation: 0,
            sha256: db::evidence_spool::sha256_hex(b"candidate"),
            content: "candidate".into(),
        }],
    ));
    let restore = preauthorize(&pool, &plan, "item", 0, &restoring, &payload).await?;
    assert!(restore.sources.is_empty());
    assert!(restore.into_launch().is_err());
    let counts:(i64,i64,i64) = sqlx::query_as("SELECT (SELECT count(*) FROM review_unconfined_provider_owners),
        (SELECT count(*) FROM review_source_release_admissions),(SELECT count(*) FROM public.publication_guards WHERE store_id=current_setting('chainworks.store_id') AND relation='execution_source_scopes')")
        .fetch_one(&pool).await?;
    assert_eq!(counts, (0, 0, 0));
    sqlx::query("UPDATE runs SET cancellation_requested_at='now' WHERE id=$1")
        .bind(&run)
        .execute(&pool)
        .await?;
    assert!(preauthorize(&pool, &plan, "item", 0, &req, &payload)
        .await
        .is_err());
    Ok(())
}

#[test]
fn actual_stage_task_slot_cannot_authorize_another_frozen_task_of_the_same_role() -> Result<()> {
    let (mut plan, mut facts, req) = frozen(json!("LOCAL"))?;
    let tasks = &mut plan.states.get_mut("work").unwrap().tasks;
    let mut second = tasks[0].clone();
    second.task_name = "second".into();
    tasks.push(second);
    facts.work_item_id = format!("p058-invoke:{}:0", facts.stage_execution_id);
    validate_binding(&plan, &facts, &req)?;
    facts.task_name = "second".into();
    assert!(
        validate_binding(&plan, &facts, &req).is_err(),
        "an active claim for the first slot cannot select the second task"
    );
    Ok(())
}

#[tokio::test]
async fn unanswered_early_authorization_is_not_recorded_as_denial() -> Result<()> {
    let (pool, plan, req, payload) = seeded_claim("").await?;
    let store: String = sqlx::query_scalar("SELECT current_setting('chainworks.store_id')")
        .fetch_one(&pool)
        .await?;
    sqlx::query("UPDATE stage_executions SET started_at='2026-12-28T00:00:00Z' WHERE id=$1")
        .bind(&req.stage_execution_id)
        .execute(&pool)
        .await?;
    // A command holds this owner's frontier row while the check waits for it.
    let server = crate::pg_fixture::server().await?;
    let mut command = server.begin().await?;
    sqlx::query("SELECT 1 FROM public.execution_frontiers WHERE store_id=$1 FOR UPDATE")
        .bind(&store)
        .execute(&mut *command)
        .await?;
    let (checked, released) = tokio::join!(
        preauthorize(&pool, &plan, "item", 0, &req, &payload),
        async {
            // Outlast the owner's three-second lock timeout.
            tokio::time::sleep(std::time::Duration::from_secs(4)).await;
            command.rollback().await
        }
    );
    released?;
    let error = checked
        .err()
        .context("a check without an answer cannot authorize")?;
    assert_eq!(
        error.to_string(),
        "input_context_review_source_check_unavailable"
    );
    let observed: (String, Option<String>) =
        sqlx::query_as("SELECT status,validation_failure_json FROM stage_executions WHERE id=$1")
            .bind(&req.stage_execution_id)
            .fetch_one(&pool)
            .await?;
    assert_eq!(observed, ("running".into(), None));
    preauthorize(&pool, &plan, "item", 0, &req, &payload).await?;
    Ok(())
}

#[cfg(target_os = "macos")]
async fn open_with_writer(path: &std::path::Path) -> Result<PgPool> {
    let pool = crate::pg_fixture::open(&path.display().to_string()).await?;
    db::writer::register_shared_writer(&pool, Arc::new(db::writer::DbWriter::new(pool.clone())))
        .await?;
    Ok(pool)
}

#[cfg(target_os = "macos")]
async fn start_controller(pool: &PgPool) -> Result<ScopeController> {
    ScopeController::start(pool, crate::execution_broker::current_controller_identity()?).await
}

#[cfg(target_os = "macos")]
async fn wait_for_marker(
    child: &mut std::process::Child,
    marker: &std::path::Path,
    exit_msg: &str,
) -> Result<std::path::PathBuf> {
    tokio::time::timeout(std::time::Duration::from_secs(30), async {
        while !marker.is_file() {
            ensure!(child.try_wait()?.is_none(), "{exit_msg}");
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        Ok::<_, anyhow::Error>(())
    })
    .await??;
    Ok(std::path::PathBuf::from(std::fs::read_to_string(marker)?))
}

#[cfg(target_os = "macos")]
async fn custody_state(pool: &PgPool) -> Result<String> {
    Ok(sqlx::query_scalar(
        "SELECT CASE WHEN completed_at IS NULL THEN 'pending' ELSE 'complete' END FROM public.execution_source_custody WHERE store_id=current_setting('chainworks.store_id') AND prepared_at IS NOT NULL",
    )
    .fetch_one(pool)
    .await?)
}

#[cfg(target_os = "macos")]
const CLEANUP_CHILD_ARGS: &[&str] = &[
    "--exact",
    "execution_source_dispatch::tests::source_cleanup_controller_child",
    "--ignored",
    "--nocapture",
];

#[cfg(target_os = "macos")]
#[tokio::test]
#[ignore = "owned child of the source cleanup restart test"]
async fn source_cleanup_controller_child() -> Result<()> {
    use std::io::BufRead;
    let lab = std::path::PathBuf::from(
        std::env::var_os("CHAINWORKS_TEST_CLEANUP_CHILD_DIR")
            .context("missing owned child directory")?,
    );
    if std::env::var_os("CHAINWORKS_TEST_RECOVER_BEFORE_RMDIR").is_some() {
        let pool = open_with_writer(&lab.join("state.db")).await?;
        let controller = start_controller(&pool).await?;
        let (_stop, rx) = watch::channel(false);
        run_source_cleanup(Arc::new(controller), rx).await;
        anyhow::bail!("intermediate cleanup unexpectedly finished");
    }
    let (pool, _, req, _) = seeded_claim(&lab.join("state.db").display().to_string()).await?;
    let id = uuid::Uuid::new_v4().to_string();
    let controller = start_controller(&pool).await?;
    let plan = plan_owned_runtime(&controller, &id).await?;
    if let Some(mode) = std::env::var_os("CHAINWORKS_TEST_BEFORE_SCOPE") {
        use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
        let root = plan.root();
        let _owned_runtime = if mode == "cancelled" {
            let (started, ready) = tokio::sync::oneshot::channel();
            let preparation = tokio::spawn(async move {
                started.send(()).unwrap();
                std::future::pending::<()>().await;
                plan.create().await
            });
            ready.await?;
            preparation.abort();
            assert!(preparation.await.is_err_and(|e| e.is_cancelled()));
            None
        } else if mode == "partial" {
            // Exact intermediate on-disk state between mkdir and first marker.
            std::fs::DirBuilder::new().mode(0o700).create(&root)?;
            None
        } else {
            let runtime = plan.create().await?;
            if mode == "unauthenticated" {
                let marker = root.join(".source-cleanup-v1");
                let bytes = std::fs::read(&marker)?;
                std::fs::remove_file(&marker)?;
                std::fs::write(&marker, bytes)?;
                std::fs::set_permissions(marker, std::fs::Permissions::from_mode(0o400))?;
            }
            Some(runtime)
        };
        std::fs::write(
            lab.join("prepared.tmp"),
            root.as_os_str().as_encoded_bytes(),
        )?;
        std::fs::rename(lab.join("prepared.tmp"), lab.join("prepared"))?;
        let mut line = String::new();
        std::io::stdin().lock().read_line(&mut line)?;
        if mode == "creator-drop" && line.trim() == "cancel" {
            let (started, ready) = tokio::sync::oneshot::channel();
            let preparation = tokio::spawn(async move {
                let _runtime_until_scope_preparation_returns = _owned_runtime;
                started.send(()).unwrap();
                std::future::pending::<()>().await;
            });
            ready.await?;
            preparation.abort();
            assert!(preparation.await.is_err_and(|e| e.is_cancelled()));
            std::io::stdin().lock().read_line(&mut line)?;
        }
        anyhow::bail!("owned child released without forced stop");
    }
    let runtime = plan.create().await?;
    let active = ActiveWorkflowExecution::for_dispatch(
        &pool,
        req.run_id,
        req.stage_execution_id.as_deref().unwrap(),
        &req.agent_execution_id.unwrap().to_string(),
        "item",
        0,
    )
    .await?;
    let (scope, attachment) = ExecutionBrokerScope::prepare(
        &controller,
        active,
        runtime.clone(),
        &req,
        vec![],
        SourceBridgeInstallation::from_path(std::path::Path::new("/usr/bin/true"))?,
    )
    .await?;
    // Hand off database ownership while keeping the observed process,
    // descriptors and runtime alive. A replacement must still defer cleanup
    // until the original process actually exits.
    pool.close().await;
    std::fs::write(
        lab.join("prepared.tmp"),
        runtime.root().as_os_str().as_encoded_bytes(),
    )?;
    std::fs::rename(lab.join("prepared.tmp"), lab.join("prepared"))?;
    // Closing the fixture pool releases its PostgreSQL lease asynchronously.
    // Keep the runtime polling that task while this live controller waits.
    let line = tokio::task::spawn_blocking(|| {
        let mut line = String::new();
        std::io::stdin().lock().read_line(&mut line)?;
        Ok::<_, std::io::Error>(line)
    })
    .await??;
    if line.trim() == "crash" {
        std::process::exit(0);
    } // deliberate loss before revocation or runtime Drop
    scope.revoke().await?;
    drop((scope, attachment, runtime));
    Ok(())
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn restart_cleanup_holds_live_controller_then_removes_crashed_owned_runtime() -> Result<()> {
    use std::{
        io::Write,
        process::{Command, Stdio},
        time::Duration,
    };
    let dir = tempfile::tempdir()?;
    let mut child = Command::new(std::env::current_exe()?)
        .args(CLEANUP_CHILD_ARGS)
        .env("CHAINWORKS_TEST_CLEANUP_CHILD_DIR", dir.path())
        .stdin(Stdio::piped())
        .spawn()?;
    let root = wait_for_marker(
        &mut child,
        &dir.path().join("prepared"),
        "owned cleanup child exited before preparation",
    )
    .await?;
    let pool = open_with_writer(&dir.path().join("state.db")).await?;
    let controller = Arc::new(start_controller(&pool).await?);
    let (tx, rx) = watch::channel(false);
    let worker = tokio::spawn(run_source_cleanup(controller.clone(), rx));
    tokio::time::timeout(Duration::from_secs(15), async {
        while sqlx::query_scalar::<_, i64>("SELECT attempts FROM public.execution_source_custody WHERE store_id=current_setting('chainworks.store_id') AND prepared_at IS NOT NULL")
            .fetch_one(&pool)
            .await?
            == 0
        {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        Ok::<(), anyhow::Error>(())
    })
    .await??;
    assert!(root.is_dir(), "the replaced but live controller still owns this runtime");
    assert_eq!(custody_state(&pool).await?, "pending");
    child.stdin.take().context("missing owned child input")?.write_all(b"crash\n")?;
    ensure!(child.wait()?.success(), "owned child failed");
    tokio::time::timeout(Duration::from_secs(20), worker).await??;
    drop(tx);
    assert_eq!(custody_state(&pool).await?, "complete");
    assert!(!root.exists());
    assert!(controller.pending_cleanup().await?.is_empty());
    let owned: bool = sqlx::query_scalar("SELECT EXISTS (
        SELECT 1 FROM public.publication_guards WHERE store_id=current_setting('chainworks.store_id')
        AND relation='execution_source_scopes')").fetch_one(&pool).await?;
    assert!(!owned, "the replaced controller retained an active grant");
    Ok(())
}

#[test]
fn active_phase_slot_and_implicit_stage_owner_are_frozen() -> Result<()> {
    let (mut plan, mut facts, req) = frozen(json!("LOCAL"))?;
    facts.work_item_id = format!("p058-invoke:{}:0", facts.stage_execution_id);
    let state = plan.states.get_mut("work").unwrap();
    state.is_manual_gate = true;
    let mut after = state.tasks[0].clone();
    after.task_name = "after".into();
    state.post_approval_tasks = vec![after];
    validate_binding(&plan, &facts, &req)?;
    facts.task_name = "after".into();
    assert!(validate_binding(&plan, &facts, &req).is_err());
    facts.approval_granted = true;
    validate_binding(&plan, &facts, &req)?;
    facts.task_name = "publish".into();
    assert!(validate_binding(&plan, &facts, &req).is_err());
    plan.states.get_mut("work").unwrap().post_approval_tasks[0]
        .agent
        .agent_id = "inactive".into();
    assert!(validate_binding(&plan, &facts, &req).is_err());
    let state = plan.states.get_mut("work").unwrap();
    state.tasks.clear();
    state.post_approval_tasks.clear();
    facts.task_name = "work".into();
    facts.allowed_outputs.clear();
    validate_binding(&plan, &facts, &req)?;
    Ok(())
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn kill_before_scope_insert_recovers_marked_runtime_and_holds_partial() -> Result<()> {
    use std::{
        os::unix::fs::MetadataExt,
        path::PathBuf,
        process::{Command, Stdio},
        time::Duration,
    };
    // Each child reports a newly allocated synthetic root. Dispose of the
    // partial fixture only when its original inode still belongs to this test.
    struct OwnedFixture(PathBuf, u64, u64);
    impl Drop for OwnedFixture {
        fn drop(&mut self) {
            if std::fs::symlink_metadata(&self.0)
                .is_ok_and(|m| m.is_dir() && m.dev() == self.1 && m.ino() == self.2)
            {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
    }
    for mode in [
        "creator-drop",
        "interrupted",
        "replacement",
        "occupied",
        "marked",
        "partial",
        "unauthenticated",
        "cancelled",
    ] {
        let dir = tempfile::tempdir()?;
        let unrelated = tempfile::Builder::new()
            .prefix("cws-")
            .tempdir_in("/private/tmp")?;
        std::fs::write(unrelated.path().join("keep"), b"owned unrelated fixture")?;
        let exe = std::env::current_exe()?;
        let mut command = if mode == "creator-drop" {
            // The UUID root is generated inside the child. Deny only final
            // rmdir of cws roots for this fixture process and allow all children.
            let mut command = Command::new("/usr/bin/sandbox-exec");
            command.args(["-p", r##"(version 1)(allow default)(deny file-write-unlink (regex #"^/private/tmp/cws-[a-f0-9]+$"))"##]).arg(exe);
            command
        } else {
            Command::new(exe)
        };
        let mut child = command
            .args(CLEANUP_CHILD_ARGS)
            .env("CHAINWORKS_TEST_CLEANUP_CHILD_DIR", dir.path())
            .env("CHAINWORKS_TEST_BEFORE_SCOPE", mode)
            .stdin(Stdio::piped())
            .spawn()?;
        let path = wait_for_marker(
            &mut child,
            &dir.path().join("prepared"),
            "test child exited early",
        )
        .await?;
        let _owned = if mode == "cancelled" {
            assert!(!path.exists());
            None
        } else {
            let m = std::fs::symlink_metadata(&path)?;
            Some(OwnedFixture(path.clone(), m.dev(), m.ino()))
        };
        if mode == "creator-drop" {
            use std::io::Write;
            assert!(path.join(".source-cleanup-v1").is_file());
            child.stdin.as_mut().unwrap().write_all(b"cancel\n")?;
            tokio::time::timeout(Duration::from_secs(8), async {
                while std::fs::read_dir(&path)
                    .context("fixture sandbox must hold the creator at final rmdir")?
                    .next()
                    .is_some()
                {
                    ensure!(
                        child.try_wait()?.is_none(),
                        "creator exited before marker unlink"
                    );
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
                Ok::<_, anyhow::Error>(())
            })
            .await
            .context("creator drain did not reach final rmdir")??;
            let original = _owned.as_ref().unwrap();
            let meta = std::fs::symlink_metadata(&path)?;
            assert_eq!((original.1, original.2), (meta.dev(), meta.ino()));
        }
        child.kill()?;
        child.wait()?;
        let mut _replacement = None;
        if matches!(mode, "interrupted" | "replacement" | "occupied") {
            // Refuse only the final rmdir in this recovery process. All unlink
            // and custody operations before it run through production code.
            let mut first_restart = Command::new("/usr/bin/sandbox-exec")
                .arg("-D")
                .arg(format!("ROOT={}", path.display()))
                .args([
                    "-p",
                    "(version 1)(allow default)(deny file-write-unlink (literal (param \"ROOT\")))",
                ])
                .arg(std::env::current_exe()?)
                .args(CLEANUP_CHILD_ARGS)
                .env("CHAINWORKS_TEST_CLEANUP_CHILD_DIR", dir.path())
                .env("CHAINWORKS_TEST_RECOVER_BEFORE_RMDIR", "1")
                .spawn()?;
            let empty = tokio::time::timeout(Duration::from_secs(8), async {
                loop {
                    ensure!(
                        first_restart.try_wait()?.is_none(),
                        "intermediate controller exited early"
                    );
                    if std::fs::read_dir(&path)?.next().is_none() {
                        return Ok::<_, anyhow::Error>(());
                    }
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            })
            .await;
            if first_restart.try_wait()?.is_none() {
                first_restart.kill()?;
                first_restart.wait()?;
            }
            empty??;
            let before = _owned.as_ref().unwrap();
            let empty_root = std::fs::symlink_metadata(&path)?;
            assert_eq!((empty_root.dev(), empty_root.ino()), (before.1, before.2));
            if mode == "replacement" {
                let parked = unrelated.path().join("original");
                std::fs::rename(&path, &parked)?;
                // Copy extended attributes as well as permissions. Any durable
                // proof attached to the original must remain inode-specific.
                ensure!(Command::new("/bin/cp")
                    .arg("-pR")
                    .arg(&parked)
                    .arg(&path)
                    .status()?
                    .success());
                let replacement = std::fs::symlink_metadata(&path)?;
                assert_ne!(replacement.ino(), empty_root.ino());
                let final_tag = |dir: &std::path::Path| -> Result<Vec<u8>> {
                    let output = Command::new("/usr/bin/xattr")
                        .args(["-p", "com.chainworks.source-final-rmdir-v1"])
                        .arg(dir)
                        .output()?;
                    ensure!(output.status.success() && !output.stdout.is_empty());
                    Ok(output.stdout)
                };
                assert!(final_tag(&parked)? == final_tag(&path)?);
                _replacement = Some(OwnedFixture(
                    path.clone(),
                    replacement.dev(),
                    replacement.ino(),
                ));
            } else if mode == "occupied" {
                std::fs::write(path.join("unknown"), b"keep")?;
            }
        }
        let pool = open_with_writer(&dir.path().join("state.db")).await?;
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT count(*) FROM public.publication_guards WHERE store_id=current_setting('chainworks.store_id') AND relation='execution_source_scopes'")
                .fetch_one(&pool)
                .await?,
            0
        );
        let controller = Arc::new(start_controller(&pool).await?);
        let (stop, rx) = watch::channel(false);
        let attempts_before: i64 =
            sqlx::query_scalar("SELECT attempts FROM public.execution_source_custody WHERE store_id=current_setting('chainworks.store_id') AND prepared_at IS NULL")
                .fetch_one(&pool)
                .await?;
        let worker = tokio::spawn(run_source_cleanup(controller, rx));
        if matches!(
            mode,
            "creator-drop" | "marked" | "cancelled" | "interrupted"
        ) {
            tokio::time::timeout(Duration::from_secs(6), worker)
                .await
                .with_context(|| format!("creation cleanup failed to settle {mode} root"))??;
            assert!(!path.exists(), "marked runtime stranded before first scope");
            assert_eq!(
                sqlx::query_scalar::<_, i64>("SELECT count(*) FROM public.execution_source_custody WHERE store_id=current_setting('chainworks.store_id') AND prepared_at IS NULL")
                    .fetch_one(&pool)
                    .await?,
                0
            );
        } else {
            tokio::time::timeout(Duration::from_secs(4), async {
                loop {
                    let n = sqlx::query_scalar::<_, i64>(
                        "SELECT attempts FROM public.execution_source_custody WHERE store_id=current_setting('chainworks.store_id') AND prepared_at IS NULL",
                    )
                    .fetch_one(&pool)
                    .await?;
                    if n > attempts_before {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
                Ok::<_, anyhow::Error>(())
            })
            .await??;
            assert!(
                path.is_dir(),
                "partial layout removed without custody proof"
            );
            stop.send_replace(true);
            worker.await?;
            if mode == "occupied" {
                assert_eq!(std::fs::read(path.join("unknown"))?, b"keep");
            }
        }
        assert_eq!(
            std::fs::read(unrelated.path().join("keep"))?,
            b"owned unrelated fixture"
        );
    }
    Ok(())
}

#[cfg(target_os = "macos")]
#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
async fn orchestrator_outputless_owner_reaches_native_scoped_dispatch() -> Result<()> {
    outputless_owner_dispatch(false).await
}

/// PostgreSQL closes the connection recording the release, after the provider
/// is confined and before its first protected byte.
#[cfg(target_os = "macos")]
#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
async fn outage_before_the_confined_prompt_requeues_the_same_attempt() -> Result<()> {
    outputless_owner_dispatch(true).await
}

#[cfg(target_os = "macos")]
async fn outputless_owner_dispatch(outage: bool) -> Result<()> {
    use crate::{
        event_bus::new_bus, executor::BackgroundExecutor, orchestrator::Orchestrator,
        work_queue::WorkQueue,
    };
    let temp = tempfile::tempdir_in("/private/tmp")?;
    let root = temp.path().canonicalize()?;
    let binary = root.join("peer");
    ensure!(std::process::Command::new("/usr/bin/clang")
        .args([
            "-DOUTPUTLESS_OWNER_TEST",
            "src/execution_broker/tests/peer.c",
            "-o"
        ])
        .arg(&binary)
        .status()?
        .success());
    let (base, _, _) = frozen(json!("LOCAL"))?;
    let mut wf: Value = serde_json::from_str(&base.workflow_snapshot_json)?;
    wf["states"]["work"].as_object_mut().unwrap().remove("run");
    let plan = workflow::compiler::compile_from_snapshot_json(
        &wf.to_string(),
        &base.catalog_snapshot_json,
        root.to_str().unwrap(),
    )?;
    assert!(plan.states["work"].tasks.is_empty());
    let pool = crate::pg_fixture::open(&format!(
        "{}",
        root.join("owned.db").display()
    ))
    .await?;
    db::writer::register_shared_writer(&pool, Arc::new(db::writer::DbWriter::new(pool.clone())))
        .await?;
    let now = chrono::Utc::now().to_rfc3339();
    let idea = domain::ids::IdeaId::new().to_string();
    let run = RunId::new();
    let stage = StageExecutionId::new();
    let workspace = root.to_str().unwrap();
    sqlx::query(
        "INSERT INTO ideas(id,title,body,created_at) VALUES($1,'test','owned synthetic mission',$2)",
    )
    .bind(&idea)
    .bind(&now)
    .execute(&pool)
    .await?;
    sqlx::query("INSERT INTO runs(id,idea_id,status,workflow_id,workflow_title,workspace_root,artifact_root,started_at,current_state,
        workflow_yaml_path,agent_catalog_yaml_path,workflow_snapshot_json,workflow_snapshot_hash,catalog_snapshot_json,catalog_snapshot_hash)
        VALUES($1,$2,'running','load','Load',$3,$4,$5,'work','frozen-workflow','frozen-catalog',$6,$7,$8,$9)")
        .bind(run.to_string()).bind(&idea).bind(workspace).bind(workspace).bind(&now)
        .bind(&plan.workflow_snapshot_json).bind(&plan.workflow_snapshot_hash)
        .bind(&plan.catalog_snapshot_json).bind(&plan.catalog_snapshot_hash).execute(&pool).await?;
    sqlx::query("INSERT INTO stage_executions(id,run_id,stage_id,label,status,started_at) VALUES($1,$2,'work','Work','running',$3)")
        .bind(stage.to_string()).bind(run.to_string()).bind(&now).execute(&pool).await?;
    let events = new_bus(32);
    let queue = WorkQueue::new(pool.clone());
    let orchestrator = Arc::new(Orchestrator::new(
        pool.clone(),
        events.clone(),
        queue.clone(),
    ));
    orchestrator.advance_run(run).await?;
    let item = format!("p058-invoke:{stage}:0");
    let payload: String = sqlx::query_scalar("SELECT payload_json FROM work_items WHERE id=$1")
        .bind(&item)
        .fetch_one(&pool)
        .await?;
    let payload: Value = serde_json::from_str(&payload)?;
    assert_eq!(payload["task_name"], "work");
    assert_eq!(payload["task_outputs"], json!([]));
    let mut manager = AcpRuntimeManager::new_with_adapters(vec![Arc::new(
        acp::adapters::claude::ClaudeAgentAdapter::new_with_binary(binary.to_str().unwrap()),
    )]);
    manager.install_broker_only_source_provider(
        "claude",
        &db::evidence_spool::sha256_hex(&std::fs::read(&binary)?),
    )?;
    let controller = Arc::new(start_controller(&pool).await?);
    let dispatch = Arc::new(SourceDispatch::new(
        controller,
        SourceBridgeInstallation::from_path(&binary)?,
    ));
    let executor =
        BackgroundExecutor::new(pool.clone(), queue, orchestrator, Arc::new(manager), events)
            .with_source_dispatch(Some(dispatch));
    if outage {
        let closed = crate::pg_fixture::WriteProbe::install(
            &pool,
            "publication_guards",
            "INSERT",
            "NEW.relation='control_review_source_release_admissions'",
            "PERFORM pg_terminate_backend(pg_backend_pid())",
        )
        .await?;
        tokio::time::timeout(std::time::Duration::from_secs(30), async {
            while !executor.process_next_item().await? {
                tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            }
            Ok::<(), anyhow::Error>(())
        })
        .await??;
        let held: (String, Option<String>, String, String, Option<String>) = sqlx::query_as(
            "SELECT w.status,w.last_error,s.status,r.status,s.validation_failure_json
             FROM work_items w JOIN runs r ON r.id=w.run_id JOIN stage_executions s ON s.run_id=r.id WHERE w.id=$1",
        )
        .bind(&item)
        .fetch_one(&pool)
        .await?;
        assert_eq!(
            (held.0.as_str(), held.1.as_deref(), held.2.as_str(), held.3.as_str()),
            (
                "pending",
                Some("transient_persistence_contention: input_context_review_source_check_unavailable"),
                "running",
                "running"
            )
        );
        assert!(!held.4.unwrap_or_default().contains("denied"));
        closed.remove().await?;
        sqlx::query("UPDATE work_items SET scheduled_at='2000-01-01T00:00:00Z' WHERE id=$1")
            .bind(&item)
            .execute(&pool)
            .await?;
    }
    tokio::time::timeout(std::time::Duration::from_secs(30), async {
        while !executor.process_next_item().await? {
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        Ok::<(), anyhow::Error>(())
    })
    .await??;
    assert_eq!(
        sqlx::query_scalar::<_, String>("SELECT status FROM work_items WHERE id=$1")
            .bind(&item)
            .fetch_one(&pool)
            .await?,
        "completed"
    );
    let proof: Vec<(bool, String)> = sqlx::query_as(
        "SELECT NOT EXISTS(SELECT 1 FROM public.publication_guards g
            WHERE g.store_id=c.store_id AND g.relation='execution_source_scopes' AND g.identity=c.scope_id),
            c.execution_facts_json::jsonb->>'task_name'
         FROM public.execution_source_custody c
         WHERE c.store_id=current_setting('chainworks.store_id')
           AND c.execution_facts_json::jsonb->>'work_item_id'=$1
           AND c.prepared_at IS NOT NULL AND c.observed_at IS NOT NULL",
    )
    .bind(&item)
    .fetch_all(&pool)
    .await?;
    // Each launch had its own scope, and none of them is still open.
    assert_eq!(proof, vec![(true, "work".into()); 1 + usize::from(outage)]);
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM public.execution_source_custody WHERE store_id=current_setting('chainworks.store_id') AND prepared_at IS NULL")
            .fetch_one(&pool)
            .await?,
        0
    );
    executor.shutdown_source_dispatch().await?;
    Ok(())
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn unselected_route_resolves_only_effective_pinned_task_slot() -> Result<()> {
    let (pool, mut plan, req, _) = seeded_claim("").await?;
    let mut item = db::repos::work_items::find_by_id(&pool, "item")
        .await?
        .unwrap();
    let attempt: StageExecutionId = req.stage_execution_id.as_deref().unwrap().parse()?;
    item.id = format!("p058-invoke:{attempt}:0");
    let state = plan.states.get_mut("work").unwrap();
    state.is_manual_gate = true;
    let mut after = state.tasks[0].clone();
    after.task_name = "after".into();
    after.agent.provider = "antigravity".into();
    state.post_approval_tasks = vec![after];
    let path = "/usr/bin/true";
    let mut manager = AcpRuntimeManager::new_with_adapters(vec![Arc::new(
        acp::adapters::claude::ClaudeAgentAdapter::new_with_binary(path),
    )]);
    manager.install_broker_only_source_provider(
        "claude",
        &db::evidence_spool::sha256_hex(&std::fs::read(path)?),
    )?;
    assert!(
        selected(
            &pool,
            &manager,
            Some(&plan),
            "antigravity",
            &item,
            Some(attempt),
            "alpha",
            "after"
        )
        .await?
    );
    let id = uuid::Uuid::new_v4().to_string();
    sqlx::query("INSERT INTO approvals(id,run_id,stage_id,decision,requested_at,decided_at) VALUES($1,$2,'work','granted','now','now')")
        .bind(&id).bind(req.run_id.to_string()).execute(&pool).await?;
    sqlx::query(
        "INSERT INTO workflow_gate_approval_attempts(approval_id,stage_execution_id) VALUES($1,$2)",
    )
    .bind(&id)
    .bind(attempt.to_string())
    .execute(&pool)
    .await?;
    assert!(
        !selected(
            &pool,
            &manager,
            Some(&plan),
            "antigravity",
            &item,
            Some(attempt),
            "alpha",
            "after"
        )
        .await?
    );
    assert!(
        selected(
            &pool,
            &manager,
            Some(&plan),
            "antigravity",
            &item,
            Some(attempt),
            "alpha",
            "publish"
        )
        .await?
    );
    Ok(())
}
