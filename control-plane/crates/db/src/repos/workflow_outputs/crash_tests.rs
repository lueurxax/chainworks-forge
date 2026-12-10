//! Physical process cuts at the existing storage/acceptance API boundaries.
//! The child never runs destructors: its owner waits for a durable marker and
//! sends SIGKILL. The resumed request uses the ordinary full preparation path.
use super::*;
use anyhow::Context;
use domain::ids::{IdeaId, StageExecutionId};
use serde::{Deserialize, Serialize};
use std::{
    fs::File,
    io::Write,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::Arc,
    time::{Duration, Instant},
};

const CUTS: [&str; 6] = [
    "reserved",
    "bodies_durable",
    "postgres_committed",
    "prepared",
    "settlement_uncommitted",
    "accepted_before_reply",
];
const KEY: &str = "physical-crash-publication";

#[derive(Serialize, Deserialize)]
struct Scenario {
    sqlite_url: String,
    run: RunId,
    stage: String,
    cut: String,
    marker: PathBuf,
}

fn values() -> BTreeMap<String, String> {
    BTreeMap::from([
        (
            "proposal_review_a".into(),
            "Первая ревизия после сбоя".into(),
        ),
        (
            "proposal_review_b".into(),
            "second source after crash".into(),
        ),
        (
            "proposal_review_c".into(),
            "third source after crash".into(),
        ),
    ])
}

fn request<'a>(scenario: &'a Scenario, values: &'a BTreeMap<String, String>) -> CommitOutputs<'a> {
    CommitOutputs {
        run_id: scenario.run,
        stage_execution_id: &scenario.stage,
        agent_execution_id: None,
        expected_generation: 1,
        idempotency_key: KEY,
        inputs: &[],
        outputs: values,
    }
}

async fn open(scenario: &Scenario) -> Result<(SqlitePool, sqlx::PgPool)> {
    let pool = crate::pool::create_pool(&scenario.sqlite_url).await?;
    crate::writer::register_shared_writer(
        &pool,
        Arc::new(crate::writer::DbWriter::new(pool.clone())),
    )
    .await?;
    let postgres = sqlx::postgres::PgPoolOptions::new()
        .max_connections(3)
        .connect(&std::env::var("REVIEW_STORAGE_TEST_DATABASE_URL")?)
        .await?;
    review_storage::install_backend(&pool, postgres.clone()).await?;
    Ok((pool, postgres))
}

async fn pause_at(scenario: &Scenario, phase: &str) -> Result<()> {
    if scenario.cut == phase {
        let temporary = scenario.marker.with_extension("pending");
        let mut marker = File::create(&temporary)?;
        marker.write_all(phase.as_bytes())?;
        marker.sync_all()?;
        std::fs::rename(temporary, &scenario.marker)?;
        loop {
            tokio::time::sleep(Duration::from_secs(60)).await;
        }
    }
    Ok(())
}

/// Selected only by the owning parent, never by the registered parent filter.
#[tokio::test]
#[ignore = "owned subprocess helper; requires its scenario path"]
async fn review_storage_crash_child() -> Result<()> {
    let scenario: Scenario = serde_json::from_slice(&std::fs::read(std::env::var(
        "CHAINWORKS_REVIEW_STORAGE_CRASH_SCENARIO",
    )?)?)?;
    let (pool, _postgres) = open(&scenario).await?;
    let values = values();
    let req = request(&scenario, &values);
    let mut conn = pool.acquire().await?;
    let mut prepared =
        PreparedCommit::new(&req, Objects::new(object_root(&mut conn).await?, &values)?)?;
    let route = routes::route_conn(&mut conn, scenario.run).await?;
    let body_root = bodies::root_for_conn(&mut conn).await?;
    drop(conn);

    // This fixed system-publication fixture has no optional declarations or
    // inputs. Production types/hash construction and durable operations are
    // reused; restart below must accept it through ordinary prepare/commit.
    let manifest = candidates::Manifest {
        schema_version: 1,
        run_id: scenario.run.to_string(),
        backend: review_storage::POSTGRES_BACKEND.to_owned(),
        expected_generation: req.expected_generation,
        inputs: vec![],
        absences: vec![],
        outputs: values
            .iter()
            .map(|(name, body)| {
                (
                    name.clone(),
                    bodies::BodyRef {
                        access_scope_id: format!("workflow-output:{}/{}", scenario.run, name),
                        sha256: sha256_hex(body.as_bytes()),
                        size_bytes: body.len() as i64,
                        mime_type: "text/plain; charset=utf-8".to_owned(),
                    },
                )
            })
            .collect(),
        remote_outputs: values.keys().cloned().collect(),
        sources: BTreeMap::new(),
        decisions: BTreeMap::new(),
    };
    let candidate =
        candidates::reserve(&pool, &route, manifest, KEY, &prepared.request_hash).await?;
    pause_at(&scenario, "reserved").await?;
    prepared
        .objects
        .make_durable_except(&candidate.manifest.remote_outputs)
        .await?;
    for (name, body) in &values {
        let reference = &candidate.manifest.outputs[name];
        assert_eq!(
            bodies::put(
                &body_root,
                &reference.access_scope_id,
                body.as_bytes(),
                &reference.mime_type
            )
            .await?,
            *reference
        );
    }
    pause_at(&scenario, "bodies_durable").await?;
    candidates::renew(&pool, &candidate).await?;
    candidates::publish_postgres(&pool, &candidate, &values).await?;
    pause_at(&scenario, "postgres_committed").await?;
    candidates::mark_prepared(&pool, &candidate).await?;
    pause_at(&scenario, "prepared").await?;
    prepared.route = Some(route);
    prepared.candidate = Some(candidate);
    let op = class_a_operation("workflow_outputs.commit", WriteLane::CriticalBarrier, KEY);
    let mut tx = begin_registered_immediate_transaction(&pool, op, "process_crash_test").await?;
    assert_eq!(commit_prepared_tx(&mut tx, &prepared).await?, 2);
    pause_at(&scenario, "settlement_uncommitted").await?;
    tx.commit().await?;
    pause_at(&scenario, "accepted_before_reply").await?;
    anyhow::bail!("unknown process crash cut")
}

struct OwnedChild(Child);
impl Drop for OwnedChild {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn kill_at_marker(scenario: &Scenario, config: &Path, log: &Path) -> Result<()> {
    use std::os::unix::process::ExitStatusExt;
    let output = File::create(log)?;
    let mut child = OwnedChild(
        Command::new(std::env::current_exe()?)
            .args([
                "--exact",
                "repos::workflow_outputs::crash_tests::review_storage_crash_child",
                "--ignored",
                "--nocapture",
                "--test-threads=1",
            ])
            .env("CHAINWORKS_REVIEW_STORAGE_CRASH_SCENARIO", config)
            .stdout(Stdio::from(output.try_clone()?))
            .stderr(Stdio::from(output))
            .spawn()?,
    );
    let deadline = Instant::now() + Duration::from_secs(30);
    while !scenario.marker.is_file() {
        if let Some(status) = child.0.try_wait()? {
            anyhow::bail!(
                "crash helper exited {status}: {}",
                std::fs::read_to_string(log)?
            );
        }
        anyhow::ensure!(
            Instant::now() < deadline,
            "crash helper never reached {}",
            scenario.cut
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    anyhow::ensure!(
        std::fs::read_to_string(&scenario.marker)? == scenario.cut,
        "wrong crash boundary"
    );
    // std::process::Child::kill is SIGKILL on this supported Unix host.
    child.0.kill()?;
    let status = child.0.wait()?;
    anyhow::ensure!(
        status.signal() == Some(libc::SIGKILL),
        "helper did not die by SIGKILL: {status}"
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires explicit isolated PostgreSQL fixture and owned subprocesses"]
async fn review_storage_process_crash_matrix() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut observed = vec![];
    for cut in CUTS {
        let case = root.path().join(cut);
        std::fs::create_dir(&case)?;
        let scenario = Scenario {
            sqlite_url: format!("sqlite://{}", case.join("control-plane.db").display()),
            run: RunId::new(),
            stage: StageExecutionId::new().to_string(),
            cut: cut.to_owned(),
            marker: case.join("cut-reached"),
        };
        let (pool, pg) = open(&scenario).await?;
        review_storage::initialize_backend(&pg).await?;
        let idea = IdeaId::new().to_string();
        sqlx::query("INSERT INTO ideas(id,title,body,created_at) VALUES (?,'crash','crash','now')")
            .bind(&idea)
            .execute(&pool)
            .await?;
        sqlx::query("INSERT INTO runs(id,idea_id,status,workflow_id,workflow_title,workspace_root,artifact_root,started_at,current_state) VALUES (?,?,'running','wf','wf','unused','unused','now','review')").bind(scenario.run.to_string()).bind(idea).execute(&pool).await?;
        sqlx::query("INSERT INTO stage_executions(id,run_id,stage_id,label,status,started_at) VALUES (?,?,'review','review','running','now')").bind(&scenario.stage).bind(scenario.run.to_string()).execute(&pool).await?;
        review_storage::set_route(&pool, scenario.run, 1, review_storage::POSTGRES_BACKEND).await?;
        let old = BTreeMap::from([("proposal_review_a".into(), "old accepted body".into())]);
        assert_eq!(
            commit(
                &pool,
                &CommitOutputs {
                    run_id: scenario.run,
                    stage_execution_id: &scenario.stage,
                    agent_execution_id: None,
                    expected_generation: 0,
                    idempotency_key: "prior",
                    inputs: &[],
                    outputs: &old
                }
            )
            .await?,
            1
        );
        pool.close().await;
        pg.close().await;
        let config = case.join("scenario.json");
        std::fs::write(&config, serde_json::to_vec(&scenario)?)?;
        kill_at_marker(&scenario, &config, &case.join("child.log"))?;

        let (pool, pg) = open(&scenario).await?;
        let committed = cut == "accepted_before_reply";
        assert_eq!(
            current_generation(&pool, scenario.run).await?,
            if committed { 2 } else { 1 },
            "frontier after {cut}"
        );
        let receipt_before = candidates::accepted_receipt(&pool, scenario.run, KEY).await?;
        assert_eq!(receipt_before.is_some(), committed, "receipt after {cut}");
        let (candidate, state, manifest_json): (String, String, String) = sqlx::query_as("SELECT candidate_id,state,manifest_json FROM review_storage_candidates WHERE run_id=? AND idempotency_key=?")
            .bind(scenario.run.to_string()).bind(KEY).fetch_one(&pool).await?;
        assert_eq!(
            state,
            match cut {
                "reserved" | "bodies_durable" | "postgres_committed" => "reserved",
                "prepared" | "settlement_uncommitted" => "prepared",
                _ => "accepted",
            }
        );
        let manifest: candidates::Manifest = serde_json::from_str(&manifest_json)?;
        let mut conn = pool.acquire().await?;
        let body_root = bodies::root_for_conn(&mut conn).await?;
        drop(conn);
        for reference in manifest.outputs.values() {
            assert_eq!(
                bodies::path(&body_root, reference)?.is_file(),
                cut != "reserved",
                "scoped body durability after {cut}"
            );
            if cut != "reserved" {
                assert_eq!(
                    sha256_hex(&bodies::read(&body_root, reference).await?),
                    reference.sha256
                );
            }
        }
        let remote_count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM review_storage_candidates WHERE candidate_id=$1",
        )
        .bind(&candidate)
        .fetch_one(&pg)
        .await?;
        assert_eq!(
            remote_count,
            if matches!(cut, "reserved" | "bodies_durable") {
                0
            } else {
                1
            },
            "remote durability after {cut}"
        );
        let remote_output_count: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM review_storage_outputs WHERE candidate_id=$1")
                .bind(&candidate)
                .fetch_one(&pg)
                .await?;
        assert_eq!(
            remote_output_count,
            remote_count * 3,
            "atomic remote manifest after {cut}"
        );
        let public_output_count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM workflow_output_versions WHERE run_id=? AND generation=2",
        )
        .bind(scenario.run.to_string())
        .fetch_one(&pool)
        .await?;
        let public_location_count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM review_storage_locations WHERE run_id=? AND generation=2",
        )
        .bind(scenario.run.to_string())
        .fetch_one(&pool)
        .await?;
        assert_eq!(
            public_output_count,
            if committed { 3 } else { 0 },
            "atomic public manifest after {cut}"
        );
        assert_eq!(
            public_location_count, public_output_count,
            "atomic public locators after {cut}"
        );
        let vals = values();
        for (name, body) in &vals {
            let visible = read_at(&pool, scenario.run, name, if committed { 2 } else { 1 }).await?;
            if committed {
                let visible = visible.context("committed output missing after kill")?;
                assert_eq!(visible.generation, 2);
                assert_eq!(visible.sha256, sha256_hex(body.as_bytes()));
                assert_eq!(&visible.content, body);
            } else if name == "proposal_review_a" {
                assert_eq!(
                    visible.context("old accepted output lost")?.content,
                    "old accepted body"
                );
            } else {
                assert!(visible.is_none(), "partial public output at {cut}");
            }
        }
        let req = request(&scenario, &vals);
        assert_eq!(commit(&pool, &req).await?, 2, "native retry after {cut}");
        let receipt = candidates::accepted_receipt(&pool, scenario.run, KEY)
            .await?
            .context("retry receipt missing")?;
        assert_eq!(receipt["candidate_id"], candidate);
        if let Some(before) = receipt_before {
            assert_eq!(receipt, before, "original accepted receipt changed");
        }
        let acceptance_count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM review_storage_acceptances WHERE run_id=? AND generation=2",
        )
        .bind(scenario.run.to_string())
        .fetch_one(&pool)
        .await?;
        assert_eq!(acceptance_count, 1);
        for (name, body) in &vals {
            let visible = read_at(&pool, scenario.run, name, 2)
                .await?
                .context("retry output missing")?;
            assert_eq!(visible.generation, 2);
            assert_eq!(visible.sha256, sha256_hex(body.as_bytes()));
            assert_eq!(&visible.content, body);
        }
        let later = BTreeMap::from([(
            "proposal_review_later".into(),
            "later accepted output".into(),
        )]);
        assert_eq!(
            commit(
                &pool,
                &CommitOutputs {
                    run_id: scenario.run,
                    stage_execution_id: &scenario.stage,
                    agent_execution_id: None,
                    expected_generation: 2,
                    idempotency_key: "later",
                    inputs: &[],
                    outputs: &later
                }
            )
            .await?,
            3
        );
        pg.close().await;
        assert_eq!(
            commit(&pool, &req).await?,
            2,
            "offline lost-reply replay after {cut}"
        );
        assert_eq!(
            candidates::accepted_receipt(&pool, scenario.run, KEY).await?,
            Some(receipt)
        );
        let mut changed = vals.clone();
        changed.insert("proposal_review_a".into(), "conflicting bytes".into());
        let error = commit(&pool, &request(&scenario, &changed))
            .await
            .unwrap_err();
        assert!(matches!(
            error.downcast_ref::<OutputError>(),
            Some(OutputError::IdempotencyConflict)
        ));
        assert_eq!(current_generation(&pool, scenario.run).await?, 3);
        observed.push(serde_json::json!({"cut":cut,"signal":libc::SIGKILL,"recovered_generation":2,"accepted_count":acceptance_count,"offline_original_receipt":true}));
        pool.close().await;
    }
    if let Some(report) = std::env::var_os("CHAINWORKS_REVIEW_STORAGE_RUNTIME_REPORT") {
        std::fs::write(
            PathBuf::from(report).join("process-crash-matrix.json"),
            serde_json::to_vec_pretty(
                &serde_json::json!({"contract":"review_storage_v1","passed":true,"cuts":observed}),
            )?,
        )?;
    }
    Ok(())
}
