//! Standalone file-control proof, not a migrated legacy runtime. The provider
//! below is an enforced, allowlisted staging fixture; acceptance still goes
//! through the real SQLite output repository and export through the real API.

#![cfg(unix)]

use std::{
    collections::BTreeMap,
    fs::{File, OpenOptions},
    io::{Read, Write},
    os::unix::{fs::OpenOptionsExt, process::ExitStatusExt},
    path::{Path, PathBuf},
    process::Stdio,
    sync::Arc,
    time::Duration,
};

use anyhow::{ensure, Context, Result};
use chrono::Utc;
use db::{
    evidence_spool::{sha256_hex, write_spool_file},
    repos::{
        artifacts,
        workflow_outputs::{self as outputs, CommitOutputs},
    },
};
use domain::{
    artifact::{Artifact, ArtifactFormat},
    ids::{ArtifactId, IdeaId, RunId, StageExecutionId},
};
use engine::workflow_bundle::{export_accepted_bundle, pin_file_bundle, PinnedFileBundle};
use serde::{Deserialize, Serialize};
use sqlx::PgPool;

const NAMES: [&str; 3] = [
    "proposal_current",
    "proposal_revision_summary",
    "proposal_feedback_coverage",
];
const CHILD_ROOT: &str = "CHAINWORKS_P114_FILE_CONTROL_CHILD_ROOT";
const CHILD_CUT: &str = "CHAINWORKS_P114_FILE_CONTROL_CHILD_CUT";

#[derive(Clone, Serialize, Deserialize)]
struct State {
    database_url: String,
    root: PathBuf,
    run: RunId,
    stage: String,
}

struct Fixture {
    _directory: tempfile::TempDir,
    directory: PathBuf,
    state: State,
    pool: PgPool,
}

async fn open_pool(url: &str) -> Result<PgPool> {
    let pool = crate::pg_fixture::open(url).await?;
    db::writer::register_shared_writer(&pool, Arc::new(db::writer::DbWriter::new(pool.clone())))
        .await?;
    Ok(pool)
}

impl Fixture {
    async fn new() -> Result<Self> {
        let directory = tempfile::tempdir()?;
        // Resolve macOS's /var alias before using the exporter's strict path API.
        let canonical = directory.path().canonicalize()?;
        let root = canonical.join("export");
        std::fs::create_dir(&root)?;
        File::open(&canonical)?.sync_all()?;
        let state = State {
            database_url: format!("{}", canonical.join("control-plane.db").display()),
            root,
            run: RunId::new(),
            stage: StageExecutionId::new().to_string(),
        };
        let pool = open_pool(&state.database_url).await?;
        let idea = IdeaId::new().to_string();
        sqlx::query(
            "INSERT INTO ideas(id,title,body,created_at) VALUES ($1,'file control','fixture','now')",
        )
        .bind(&idea)
        .execute(&pool)
        .await?;
        sqlx::query("INSERT INTO runs(id,idea_id,status,workflow_id,workflow_title,workspace_root,artifact_root,started_at,current_state) VALUES ($1,$2,'running','file-control','file-control',$3,$4,'now','refine')")
            .bind(state.run.to_string()).bind(idea)
            .bind(canonical.to_str().context("fixture path")?)
            .bind(state.root.to_str().context("export path")?)
            .execute(&pool).await?;
        sqlx::query("INSERT INTO stage_executions(id,run_id,stage_id,label,status,started_at) VALUES ($1,$2,'refine','file-control fixture','running','now')")
            .bind(&state.stage).bind(state.run.to_string()).execute(&pool).await?;
        persist_json(&canonical.join("state.json"), &state)?;
        assert_eq!(
            commit_indexed(&pool, &state, "old", 0, &bundle("old")).await?,
            1
        );
        export_accepted_bundle(&pool, state.run, 1, &state.root).await?;
        Ok(Self {
            _directory: directory,
            directory: canonical,
            state,
            pool,
        })
    }

    fn pointer(&self) -> PathBuf {
        self.state.root.join(format!(
            "evidence/runs/{}/workflow-bundles/current.json",
            self.state.run
        ))
    }

    async fn crash_child(&self, cut: &str) -> Result<()> {
        let log_path = self.directory.join("child.log");
        let log = File::create(&log_path)?;
        let mut child = tokio::process::Command::new(std::env::current_exe()?)
            .args([
                "--ignored",
                "--exact",
                "p114_file_control_crash_child",
                "--nocapture",
            ])
            .env(CHILD_ROOT, &self.directory)
            .env(CHILD_CUT, cut)
            .env("RUST_MIN_STACK", "8388608")
            .stdout(Stdio::from(log.try_clone()?))
            .stderr(Stdio::from(log))
            .kill_on_drop(true)
            .spawn()?;
        let marker = self.directory.join("ready.json");
        tokio::time::timeout(Duration::from_secs(45), async {
            while !marker.exists() {
                if let Some(status) = child.try_wait()? {
                    anyhow::bail!(
                        "file-control child exited {status}: {}",
                        std::fs::read_to_string(&log_path)?
                    );
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            Ok::<_, anyhow::Error>(())
        })
        .await
        .context("file-control child did not reach its durable checkpoint")??;
        let checkpoint: serde_json::Value = serde_json::from_slice(&std::fs::read(marker)?)?;
        assert_eq!(checkpoint["cut"], cut);
        assert_eq!(checkpoint["run"], self.state.run.to_string());
        // start_kill targets this owned child handle; no process-name matching.
        child.start_kill()?;
        let status = tokio::time::timeout(Duration::from_secs(5), child.wait()).await??;
        assert_eq!(status.signal(), Some(libc::SIGKILL));
        Ok(())
    }
}

fn persist_json(path: &Path, value: &impl Serialize) -> Result<()> {
    crate::parity_control::write_atomic_json(path, value)?;
    File::open(path.parent().context("marker parent")?)?.sync_all()?;
    Ok(())
}

fn bundle(label: &str) -> BTreeMap<String, String> {
    NAMES
        .into_iter()
        .map(|name| {
            (
                name.to_owned(),
                serde_json::json!({
                    "label": label, "output": name, "body": format!("{label}:{name}:").repeat(256)
                })
                .to_string(),
            )
        })
        .collect()
}

/// A stage-owned system producer keeps this experiment independent of native
/// provider admission. The acceptance and index transaction are real; this
/// fixture does not claim proposal task validation or production file routing.
async fn commit_indexed(
    pool: &PgPool,
    state: &State,
    key: &str,
    expected: i64,
    data: &BTreeMap<String, String>,
) -> Result<i64> {
    let (tx, generation) = stage_indexed(pool, state, key, expected, data).await?;
    tx.commit().await?;
    Ok(generation)
}

/// Return the real writer transaction with its generation, versions, and index
/// staged but uncommitted, so a subprocess can die at SQLite's commit boundary.
async fn stage_indexed(
    pool: &PgPool,
    state: &State,
    key: &str,
    expected: i64,
    data: &BTreeMap<String, String>,
) -> Result<(db::writer::QueuedTransaction, i64)> {
    let request = CommitOutputs {
        run_id: state.run,
        stage_execution_id: &state.stage,
        agent_execution_id: None,
        expected_generation: expected,
        idempotency_key: key,
        inputs: &[],
        outputs: data,
    };
    let prepared = outputs::prepare(pool, &request).await?;
    let mut tx = db::writer::begin_repository_transaction(pool, "workflow_outputs.commit").await?;
    let generation = outputs::commit_prepared_tx(&mut tx, &prepared).await?;
    for (name, value) in data {
        artifacts::insert_tx(
            &mut tx,
            &Artifact {
                id: ArtifactId::new(),
                run_id: state.run,
                stage_id: "refine".into(),
                agent_id: "system".into(),
                name: name.clone(),
                contract_id: name.clone(),
                format: ArtifactFormat::Json,
                file_path: format!(
                    "chainworks://runs/{}/workflow-outputs/{generation}/{name}",
                    state.run
                ),
                checksum_sha256: Some(sha256_hex(value.as_bytes())),
                size_bytes: Some(value.len() as i64),
                provider: "control_plane".into(),
                model: None,
                created_at: Utc::now(),
                is_pinned: false,
                report_kind: None,
                report_version: None,
                agent_execution_id: None,
            },
        )
        .await?;
    }
    Ok((tx, generation))
}

/// No source path is supplied by the fixture provider. It gets precisely three
/// logical destinations below this owned private directory; even traversal
/// strings cannot reach filesystem APIs. Completed reads verify exact bytes.
struct EnforcedProviderStaging<'a> {
    state: &'a State,
}

impl EnforcedProviderStaging<'_> {
    fn relative(&self, name: &str) -> Result<String> {
        ensure!(NAMES.contains(&name), "undeclared fixture output");
        Ok(format!(
            "evidence/runs/{}/stages/{}/agents/file-control-fixture/provider-staging/{name}",
            self.state.run, self.state.stage
        ))
    }

    async fn write_complete(&self, name: &str, value: &str) -> Result<()> {
        write_spool_file(
            &self.state.root,
            &self.state.run.to_string(),
            &self.relative(name)?,
            value.as_bytes(),
        )
        .await?;
        Ok(())
    }

    fn write_partial_second(&self, value: &str) -> Result<()> {
        let path = self.state.root.join(self.relative(NAMES[1])?);
        // The first spool write created and verified this fixed parent. No
        // arbitrary path, overwrite, or symlink-following is permitted here.
        ensure!(!std::fs::symlink_metadata(path.parent().unwrap())?
            .file_type()
            .is_symlink());
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&path)?;
        file.write_all(&value.as_bytes()[..value.len() / 2])?;
        file.sync_all()?;
        File::open(path.parent().unwrap())?.sync_all()?;
        Ok(())
    }

    fn read_completed(
        &self,
        expected: &BTreeMap<String, String>,
    ) -> Result<BTreeMap<String, String>> {
        let mut data = BTreeMap::new();
        for name in NAMES {
            let path = self.state.root.join(self.relative(name)?);
            ensure!(!std::fs::symlink_metadata(path.parent().unwrap())?
                .file_type()
                .is_symlink());
            let mut file = OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_NOFOLLOW)
                .open(path)?;
            ensure!(
                file.metadata()?.is_file(),
                "fixture staging must be regular files"
            );
            let mut value = String::new();
            file.read_to_string(&mut value)?;
            ensure!(
                value.len() == expected[name].len()
                    && sha256_hex(value.as_bytes()) == sha256_hex(expected[name].as_bytes()),
                "incomplete fixture output"
            );
            data.insert(name.into(), value);
        }
        Ok(data)
    }
}

/// Only invoked by the parent tests with an owned temporary directory. The
/// pending future prevents accidental progress beyond the signalled cutpoint.
#[tokio::test]
#[ignore = "owned subprocess helper; requires CHAINWORKS_P114_FILE_CONTROL_CHILD_ROOT"]
async fn p114_file_control_crash_child() -> Result<()> {
    let directory = PathBuf::from(std::env::var(CHILD_ROOT)?);
    let cut = std::env::var(CHILD_CUT)?;
    let state: State = serde_json::from_slice(&std::fs::read(directory.join("state.json"))?)?;
    let pool = open_pool(&state.database_url).await?;
    let staging = EnforcedProviderStaging { state: &state };
    let expected = bundle("new");
    assert!(staging.relative("../proposal_current").is_err());
    assert!(staging
        .write_complete("undeclared", "must not write")
        .await
        .is_err());
    staging
        .write_complete(NAMES[0], &expected[NAMES[0]])
        .await?;
    let mut uncommitted = None;
    if cut == "before_accept" {
        staging.write_partial_second(&expected[NAMES[1]])?;
        assert!(staging.read_completed(&expected).is_err());
        assert_eq!(outputs::current_generation(&pool, state.run).await?, 1);
    } else {
        ensure!(
            cut == "before_commit" || cut == "after_commit" || cut == "after_pointer",
            "unknown child checkpoint"
        );
        for name in &NAMES[1..] {
            staging.write_complete(name, &expected[*name]).await?;
        }
        let data = staging.read_completed(&expected)?;
        if cut == "before_commit" {
            let (mut tx, generation) = stage_indexed(&pool, &state, "new", 1, &data).await?;
            assert_eq!(generation, 2);
            let versions: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM workflow_output_versions WHERE run_id=$1 AND generation=2",
            )
            .bind(state.run.to_string())
            .fetch_one(&mut **tx)
            .await?;
            let indexed: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM artifacts WHERE run_id=$1 AND file_path LIKE $2",
            )
            .bind(state.run.to_string())
            .bind(format!(
                "chainworks://runs/{}/workflow-outputs/2/%",
                state.run
            ))
            .fetch_one(&mut **tx)
            .await?;
            assert_eq!(versions, 3);
            assert_eq!(indexed, 3);
            // A separate pool connection still sees only the old acceptance.
            assert_eq!(outputs::current_generation(&pool, state.run).await?, 1);
            uncommitted = Some(tx);
        } else {
            assert_eq!(commit_indexed(&pool, &state, "new", 1, &data).await?, 2);
            if cut == "after_pointer" {
                export_accepted_bundle(&pool, state.run, 2, &state.root).await?;
            }
        }
    }
    persist_json(
        &directory.join("ready.json"),
        &serde_json::json!({"cut":cut, "run":state.run}),
    )?;
    std::future::pending::<()>().await;
    // Keep the open writer transaction alive through the checkpoint and kill.
    drop(uncommitted);
    anyhow::bail!("owned child resumed past crash checkpoint")
}

async fn index_snapshot(
    pool: &PgPool,
    run: RunId,
) -> Result<BTreeMap<String, serde_json::Value>> {
    Ok(artifacts::list_by_run(pool, run)
        .await?
        .into_iter()
        .map(|artifact| Ok((artifact.file_path.clone(), serde_json::to_value(artifact)?)))
        .collect::<Result<_>>()?)
}

async fn assert_authority(
    pool: &PgPool,
    state: &State,
    generation: i64,
    label: &str,
) -> Result<()> {
    assert_eq!(
        outputs::current_generation(pool, state.run).await?,
        generation
    );
    let accepted: i64 =
        sqlx::query_scalar("SELECT count(*) FROM workflow_output_generations WHERE run_id=$1")
            .bind(state.run.to_string())
            .fetch_one(pool)
            .await?;
    let versions: i64 =
        sqlx::query_scalar("SELECT count(*) FROM workflow_output_versions WHERE run_id=$1")
            .bind(state.run.to_string())
            .fetch_one(pool)
            .await?;
    assert_eq!(
        accepted, generation,
        "one acceptance for each complete bundle"
    );
    assert_eq!(versions, 3 * generation);
    let index = index_snapshot(pool, state.run).await?;
    assert_eq!(index.len(), (3 * generation) as usize);
    for (name, expected) in bundle(label) {
        let uri = format!(
            "chainworks://runs/{}/workflow-outputs/{generation}/{name}",
            state.run
        );
        let version = outputs::read_artifact_uri(pool, state.run, &uri).await?;
        assert_eq!(version.generation, generation);
        assert_eq!(version.stage_execution_id, state.stage);
        assert_eq!(version.agent_execution_id, None);
        assert_eq!(version.content, expected);
        assert_eq!(version.sha256, sha256_hex(expected.as_bytes()));
        let artifact = &index[&uri];
        assert_eq!(artifact["checksum_sha256"], version.sha256);
        assert_eq!(artifact["size_bytes"], expected.len());
        assert_eq!(artifact["stage_id"], "refine");
        assert!(artifact["agent_execution_id"].is_null());
    }
    Ok(())
}

fn assert_pinned(
    snapshot: &PinnedFileBundle,
    state: &State,
    generation: i64,
    label: &str,
) -> Result<()> {
    assert_eq!(snapshot.run_id, state.run);
    assert_eq!(snapshot.generation, generation);
    assert_eq!(snapshot.stage_execution_id, state.stage);
    assert_eq!(snapshot.agent_execution_id, None);
    for (name, value) in bundle(label) {
        assert_eq!(snapshot.read(&name)?, value);
        assert_eq!(snapshot.hashes()[&name], sha256_hex(value.as_bytes()));
    }
    Ok(())
}

#[tokio::test]
async fn sigkill_mid_second_private_output_keeps_accepted_manifest_index_and_api() -> Result<()> {
    let f = Fixture::new().await?;
    let old = pin_file_bundle(&f.pool, f.state.run, &f.state.root).await?;
    let old_pointer = std::fs::read(f.pointer())?;
    let old_manifest = std::fs::read(f.pointer().parent().unwrap().join("1/manifest.json"))?;
    let old_index = index_snapshot(&f.pool, f.state.run).await?;
    f.crash_child("before_accept").await?;
    let reopened = open_pool(&f.state.database_url).await?;
    assert_authority(&reopened, &f.state, 1, "old").await?;
    assert_eq!(index_snapshot(&reopened, f.state.run).await?, old_index);
    assert_eq!(std::fs::read(f.pointer())?, old_pointer);
    assert_eq!(
        std::fs::read(f.pointer().parent().unwrap().join("1/manifest.json"))?,
        old_manifest
    );
    let staging = EnforcedProviderStaging { state: &f.state };
    let expected = bundle("new");
    assert_eq!(
        std::fs::read(f.state.root.join(staging.relative(NAMES[0])?))?,
        expected[NAMES[0]].as_bytes()
    );
    assert_eq!(
        std::fs::metadata(f.state.root.join(staging.relative(NAMES[1])?))?.len(),
        (expected[NAMES[1]].len() / 2) as u64
    );
    assert!(!f.state.root.join(staging.relative(NAMES[2])?).exists());
    assert!(staging.read_completed(&expected).is_err());
    assert_pinned(&old, &f.state, 1, "old")?;
    assert_pinned(
        &pin_file_bundle(&reopened, f.state.run, &f.state.root).await?,
        &f.state,
        1,
        "old",
    )?;
    assert!(
        export_accepted_bundle(&reopened, f.state.run, 2, &f.state.root)
            .await
            .is_err()
    );
    Ok(())
}

#[tokio::test]
async fn sigkill_after_all_private_outputs_before_commit_rolls_back_acceptance_and_index(
) -> Result<()> {
    let f = Fixture::new().await?;
    let old = pin_file_bundle(&f.pool, f.state.run, &f.state.root).await?;
    let old_pointer = std::fs::read(f.pointer())?;
    let old_manifest = std::fs::read(f.pointer().parent().unwrap().join("1/manifest.json"))?;
    let old_index = index_snapshot(&f.pool, f.state.run).await?;
    f.crash_child("before_commit").await?;
    let reopened = open_pool(&f.state.database_url).await?;
    assert_authority(&reopened, &f.state, 1, "old").await?;
    assert_eq!(index_snapshot(&reopened, f.state.run).await?, old_index);
    assert_eq!(std::fs::read(f.pointer())?, old_pointer);
    assert_eq!(
        std::fs::read(f.pointer().parent().unwrap().join("1/manifest.json"))?,
        old_manifest
    );
    let staging = EnforcedProviderStaging { state: &f.state };
    let expected = bundle("new");
    assert_eq!(staging.read_completed(&expected)?, expected);
    for (name, value) in expected {
        let staged = std::fs::read(f.state.root.join(staging.relative(&name)?))?;
        assert_eq!(staged, value.as_bytes());
        assert_eq!(sha256_hex(&staged), sha256_hex(value.as_bytes()));
    }
    assert_pinned(&old, &f.state, 1, "old")?;
    assert_pinned(
        &pin_file_bundle(&reopened, f.state.run, &f.state.root).await?,
        &f.state,
        1,
        "old",
    )?;
    assert!(
        export_accepted_bundle(&reopened, f.state.run, 2, &f.state.root)
            .await
            .is_err()
    );
    Ok(())
}

#[tokio::test]
async fn sigkill_after_commit_holds_new_readers_until_idempotent_export_recovery() -> Result<()> {
    let f = Fixture::new().await?;
    let old = pin_file_bundle(&f.pool, f.state.run, &f.state.root).await?;
    let old_pointer = std::fs::read(f.pointer())?;
    assert_eq!(old.read(NAMES[0])?, bundle("old")[NAMES[0]]);
    f.crash_child("after_commit").await?;
    let reopened = open_pool(&f.state.database_url).await?;
    assert_authority(&reopened, &f.state, 2, "new").await?;
    assert_eq!(std::fs::read(f.pointer())?, old_pointer);
    assert!(pin_file_bundle(&reopened, f.state.run, &f.state.root)
        .await
        .is_err());
    assert_eq!(old.read(NAMES[1])?, bundle("old")[NAMES[1]]);
    let recovered = export_accepted_bundle(&reopened, f.state.run, 2, &f.state.root).await?;
    assert_eq!(old.read(NAMES[2])?, bundle("old")[NAMES[2]]);
    assert_pinned(&old, &f.state, 1, "old")?;
    assert_pinned(&recovered, &f.state, 2, "new")?;
    let published = std::fs::read(f.pointer())?;
    export_accepted_bundle(&reopened, f.state.run, 2, &f.state.root).await?;
    assert_eq!(std::fs::read(f.pointer())?, published);
    assert_authority(&reopened, &f.state, 2, "new").await?;
    Ok(())
}

/// These are test adapters for three consumer shapes, not actual migrated
/// legacy/review/reconciliation callers. Every operation must acquire one real
/// pinned snapshot and use it for all three reads, including filename aliases.
struct ConsumerOperation {
    snapshot: PinnedFileBundle,
    aliases: [&'static str; 3],
}

impl ConsumerOperation {
    async fn pin(pool: &PgPool, state: &State, aliases: [&'static str; 3]) -> Result<Self> {
        Ok(Self {
            snapshot: pin_file_bundle(pool, state.run, &state.root).await?,
            aliases,
        })
    }

    fn read(&self, alias: &str) -> Result<String> {
        let index = self
            .aliases
            .iter()
            .position(|name| *name == alias)
            .context("undeclared consumer alias")?;
        self.snapshot.read(NAMES[index])
    }
}

const CONSUMER_ALIASES: [[&str; 3]; 3] = [
    [
        "proposal.md",
        "revision-summary.json",
        "feedback-coverage.json",
    ],
    ["review.proposal", "review.revision", "review.coverage"],
    [
        "reconcile.proposal",
        "reconcile.revision",
        "reconcile.coverage",
    ],
];

#[tokio::test]
async fn sigkill_after_pointer_keeps_pinned_consumer_adapters_coherent_on_restart() -> Result<()> {
    let f = Fixture::new().await?;
    let mut old_operations = Vec::new();
    for aliases in CONSUMER_ALIASES {
        let operation = ConsumerOperation::pin(&f.pool, &f.state, aliases).await?;
        assert_eq!(operation.read(aliases[0])?, bundle("old")[NAMES[0]]);
        old_operations.push(operation);
    }
    f.crash_child("after_pointer").await?;
    let reopened = open_pool(&f.state.database_url).await?;
    let published = std::fs::read(f.pointer())?;
    assert_authority(&reopened, &f.state, 2, "new").await?;
    let before_repair = pin_file_bundle(&reopened, f.state.run, &f.state.root).await?;
    assert_pinned(&before_repair, &f.state, 2, "new")?;
    export_accepted_bundle(&reopened, f.state.run, 2, &f.state.root).await?;
    assert_eq!(std::fs::read(f.pointer())?, published);
    for operation in old_operations {
        for index in 1..3 {
            assert_eq!(
                operation.read(operation.aliases[index])?,
                bundle("old")[NAMES[index]]
            );
        }
        assert_pinned(&operation.snapshot, &f.state, 1, "old")?;
        assert!(operation.read("../../proposal.md").is_err());
        let new = ConsumerOperation::pin(&reopened, &f.state, operation.aliases).await?;
        for index in 0..3 {
            assert_eq!(new.read(new.aliases[index])?, bundle("new")[NAMES[index]]);
        }
        assert_pinned(&new.snapshot, &f.state, 2, "new")?;
    }
    assert_authority(&reopened, &f.state, 2, "new").await?;
    Ok(())
}

#[test]
fn native_file_transport_remains_unavailable_for_targeted_repair() -> Result<()> {
    let repository = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../..");
    let mut workflow: serde_yaml::Value = serde_yaml::from_str(&std::fs::read_to_string(
        repository.join("examples/workflows/full-mvp-live.yaml"),
    )?)?;
    workflow["workflow"]["execution"]["proposal_repair"] = "targeted_v1".into();
    workflow["workflow"]["execution"]["artifact_transport"] = "files".into();
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("file-workflow.yaml");
    std::fs::write(&path, serde_yaml::to_string(&workflow)?)?;
    let error = workflow::compiler::compile(
        path.to_str().unwrap(),
        repository
            .join("examples/agents/agents.yaml")
            .to_str()
            .unwrap(),
    )
    .err()
    .context("unmigrated native file runtime must not admit P114")?
    .to_string();
    assert!(error.contains("proposal_repair"), "{error}");
    assert!(error.contains("versioned_api"), "{error}");
    Ok(())
}

#[cfg(test)]
mod pg_fixture {
    include!(concat!(env!("CARGO_MANIFEST_DIR"), "/../db/src/test_postgres.rs"));
}

#[path = "support/parity_control_bridge.rs"]
mod parity_control;
