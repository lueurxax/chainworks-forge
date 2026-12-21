use std::fs::OpenOptions;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};

use domain::{ids::AgentExecutionId, run::Run};
use db::repos::p114_rollout::catalog::{accepted_at, accepted_runs, AcceptedCatalog};

use sqlx::Connection;

use super::*;

const FILE_CONTROL_MODE: &str = "p114_proposal_file_control";

pub fn uses_file_control(plan: &workflow::plan::RunPlan) -> bool {
    plan.variables
        .get(FILE_CONTROL_MODE)
        .and_then(serde_json::Value::as_bool)
        == Some(true)
}

pub fn runtime_export_root(run: &Run) -> Result<PathBuf> {
    let path = Path::new(
        run.chainworks_meta_root
            .as_deref()
            .unwrap_or(&run.artifact_root),
    );
    let root = path
        .canonicalize()
        .context("p114_file_export_root_unavailable")?;
    open_directory(&root)?;
    Ok(root)
}

/// The provider receives only these paths. The attempt directory is private
/// to the owned subprocess and separate from the source worktree and catalog.
pub fn private_attempt_outputs(
    run: &Run,
    execution: AgentExecutionId,
) -> Result<BTreeMap<String, PathBuf>> {
    let temp = std::env::temp_dir().canonicalize()?;
    for source in std::iter::once(run.workspace_root.as_str()).chain(run.worktree_root.as_deref()) {
        let source = Path::new(source).canonicalize()?;
        ensure!(
            !temp.starts_with(source),
            "p114_private_output_root_inside_source"
        );
    }
    let base = temp.join(format!(
        "chainworks-file-{}-{execution}-{}",
        run.id,
        uuid::Uuid::new_v4()
    ));
    std::fs::DirBuilder::new().mode(0o700).create(&base)?;
    let dir = open_directory(&base)?;
    let mut paths = BTreeMap::new();
    for name in NAMES {
        let path = base.join(name);
        OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(&path)?;
        paths.insert(name.to_string(), path);
    }
    dir.sync_all()?;
    Ok(paths)
}

/// Collect the provider's final files only after the process has terminated
/// and the caller has verified its receipt. These bytes are persisted as a
/// regular scoped submission before validation or acceptance.
pub fn capture_private_attempt(
    paths: &BTreeMap<String, PathBuf>,
) -> Result<BTreeMap<String, String>> {
    ensure!(paths.len() == NAMES.len(), "p114_private_output_scope");
    let base = paths
        .get(NAMES[0])
        .and_then(|path| path.parent())
        .context("p114_private_output_scope")?;
    let directory = open_directory(base)?;
    let mut outputs = BTreeMap::new();
    let mut remaining = MAX_OUTPUT_BYTES;
    for name in NAMES {
        ensure!(
            paths.get(name) == Some(&base.join(name)),
            "p114_private_output_scope"
        );
        let file = open_at(&directory, OsStr::new(name), libc::O_RDONLY, 0)?;
        let metadata = file.metadata()?;
        ensure!(
            metadata.is_file() && metadata.len() <= remaining,
            "p114_private_output_invalid_file"
        );
        file.sync_all()?;
        let mut bytes = Vec::new();
        file.take(remaining + 1).read_to_end(&mut bytes)?;
        ensure!(bytes.len() as u64 <= remaining, "p114_private_output_size");
        ensure!(!bytes.is_empty(), "p114_private_output_incomplete");
        remaining -= bytes.len() as u64;
        outputs.insert(
            name.to_owned(),
            String::from_utf8(bytes).context("p114_private_output_encoding")?,
        );
    }
    Ok(outputs)
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct NativeManifest {
    schema_version: u32,
    run_id: RunId,
    base_generation: i64,
    source_stage_execution_id: String,
    source_agent_execution_id: String,
    settling_stage_execution_id: String,
    settling_agent_execution_id: String,
    hashes: BTreeMap<String, String>,
    sizes: BTreeMap<String, u64>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct NativePointer {
    generation: i64,
    manifest_sha256: String,
}

#[derive(Clone, Debug)]
pub struct PreparedFileBundle {
    manifest: NativeManifest,
    manifest_sha256: String,
    manifest_json: String,
    root: PathBuf,
}

fn catalog_base(root: &Path, run: RunId) -> PathBuf {
    root.join(format!("evidence/runs/{run}/native-workflow-bundles"))
}

fn catalog_relative(run: RunId, digest: &str) -> String {
    format!("evidence/runs/{run}/native-workflow-bundles/{digest}")
}

pub async fn prepare_candidate(
    pool: &PgPool,
    run: &Run,
    stage: &str,
    agent: &str,
    expected_generation: i64,
    outputs: &BTreeMap<String, String>,
    export_root: &Path,
) -> Result<PreparedFileBundle> {
    prepare_candidate_from_source(
        pool,
        run,
        stage,
        agent,
        expected_generation,
        outputs,
        export_root,
        None,
    )
    .await
}

pub async fn prepare_candidate_from_source(
    pool: &PgPool,
    run: &Run,
    stage: &str,
    agent: &str,
    expected_generation: i64,
    outputs: &BTreeMap<String, String>,
    export_root: &Path,
    source: Option<(&str, &str)>,
) -> Result<PreparedFileBundle> {
    ensure!(
        outputs.len() == NAMES.len() && NAMES.iter().all(|name| outputs.contains_key(*name)),
        "p114_file_candidate_requires_complete_bundle"
    );
    ensure!(
        outputs.values().map(String::len).sum::<usize>() as u64 <= MAX_OUTPUT_BYTES,
        "p114_file_candidate_size"
    );
    ensure!(
        expected_generation >= 0
            && expected_generation <= workflow_outputs::current_generation(pool, run.id).await?,
        "p114_file_candidate_generation"
    );
    let root = export_root.canonicalize()?;
    ensure!(
        root == runtime_export_root(run)?,
        "p114_file_export_root_scope"
    );
    let (source_stage, source_agent) = source.unwrap_or((stage, agent));
    let manifest = NativeManifest {
        schema_version: 1,
        run_id: run.id,
        base_generation: expected_generation,
        source_stage_execution_id: source_stage.to_owned(),
        source_agent_execution_id: source_agent.to_owned(),
        settling_stage_execution_id: stage.to_owned(),
        settling_agent_execution_id: agent.to_owned(),
        hashes: outputs
            .iter()
            .map(|(name, bytes)| (name.clone(), sha256_hex(bytes.as_bytes())))
            .collect(),
        sizes: outputs
            .iter()
            .map(|(name, bytes)| (name.clone(), bytes.len() as u64))
            .collect(),
    };
    let manifest_json = serde_json::to_string(&manifest)?;
    let manifest_sha256 = sha256_hex(manifest_json.as_bytes());
    let relative = catalog_relative(run.id, &manifest_sha256);
    for name in NAMES {
        write_spool_file(
            &root,
            &run.id.to_string(),
            &format!("{relative}/{name}"),
            outputs[name].as_bytes(),
        )
        .await?;
    }
    write_spool_file(
        &root,
        &run.id.to_string(),
        &format!("{relative}/manifest.json"),
        manifest_json.as_bytes(),
    )
    .await?;
    let mut path = root.join(&relative);
    loop {
        open_directory(&path)?.sync_all()?;
        if path == root {
            break;
        }
        ensure!(
            path.pop() && path.starts_with(&root),
            "p114_file_catalog_path"
        );
    }
    Ok(PreparedFileBundle {
        manifest,
        manifest_sha256,
        manifest_json,
        root,
    })
}

/// Binds the candidate manifest to the exact version rows being accepted by
/// the caller. The caller still owns current claim and selected revision CAS.
pub async fn accept_prepared_tx(
    conn: &mut PgConnection,
    prepared: &PreparedFileBundle,
    generation: i64,
) -> Result<()> {
    ensure!(
        conn.is_in_transaction(),
        "p114_file_acceptance_requires_transaction"
    );
    let m = &prepared.manifest;
    let (stage, agent, base): (String, Option<String>, i64) = sqlx::query_as(
        "SELECT stage_execution_id,agent_execution_id,base_generation
           FROM workflow_output_generations WHERE run_id=$1 AND generation=$2",
    )
    .bind(m.run_id.to_string())
    .bind(generation)
    .fetch_one(&mut *conn)
    .await?;
    ensure!(
        stage == m.settling_stage_execution_id
            && agent.as_deref() == Some(m.settling_agent_execution_id.as_str())
            && base == m.base_generation,
        "p114_file_generation_producer_drift"
    );
    let source_exists: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM workflow_output_submissions d
         WHERE d.run_id=$1 AND d.stage_execution_id=$2 AND d.agent_execution_id=$3
           AND d.task_name='refine_proposal'
           AND ((d.stage_execution_id=$4 AND d.agent_execution_id=$5)
             OR EXISTS (SELECT 1 FROM workflow_output_recovery_sources r
                   WHERE r.run_id=d.run_id AND r.stage_execution_id=$4
                     AND r.agent_execution_id=$5
                     AND r.source_agent_execution_id=d.agent_execution_id)
             OR EXISTS (SELECT 1 FROM workflow_proposal_draft_successors s
                   JOIN workflow_proposal_draft_revisions root ON root.draft_revision_id=s.root_revision_id
                   WHERE s.run_id=d.run_id AND s.stage_execution_id=$4
                     AND s.agent_execution_id=$5
                     AND root.source_agent_execution_id=d.agent_execution_id)))"
    )
    .bind(m.run_id.to_string())
    .bind(&m.source_stage_execution_id)
    .bind(&m.source_agent_execution_id)
    .bind(&m.settling_stage_execution_id)
    .bind(&m.settling_agent_execution_id)
    .fetch_one(&mut *conn).await?;
    ensure!(source_exists, "p114_file_original_submission_missing");
    let accepted: BTreeMap<String, String> = sqlx::query_as::<_, (String, String)>(
        "SELECT name,sha256 FROM workflow_output_versions WHERE run_id=$1 AND generation=$2",
    )
    .bind(m.run_id.to_string())
    .bind(generation)
    .fetch_all(&mut *conn)
    .await?
    .into_iter()
    .collect();
    ensure!(accepted == m.hashes, "p114_file_manifest_output_drift");
    sqlx::query(
        "WITH proposed AS MATERIALIZED (
    SELECT ($1)::text AS run_id, ($2)::bigint AS generation, ($3)::text AS export_root, ($4)::text AS manifest_sha256, ($5)::text AS manifest_json
)
INSERT INTO p114_native_file_bundles (run_id,generation,export_root,manifest_sha256,manifest_json)
    SELECT excluded.run_id,excluded.generation,excluded.export_root,excluded.manifest_sha256,excluded.manifest_json FROM proposed excluded
    WHERE NOT EXISTS (SELECT 1 FROM p114_native_file_bundles WHERE (p114_native_file_bundles.run_id=excluded.run_id AND p114_native_file_bundles.generation=excluded.generation))"
    ).bind(m.run_id.to_string()).bind(generation).bind(prepared.root.to_str().context("p114_file_export_path_encoding")?)
     .bind(&prepared.manifest_sha256).bind(&prepared.manifest_json).execute(&mut *conn).await?;
    let installed: String = sqlx::query_scalar(
        "SELECT manifest_sha256 FROM p114_native_file_bundles WHERE run_id=$1 AND generation=$2",
    )
    .bind(m.run_id.to_string())
    .bind(generation)
    .fetch_one(conn)
    .await?;
    ensure!(
        installed == prepared.manifest_sha256,
        "p114_file_manifest_identity_drift"
    );
    Ok(())
}

fn pin_catalog(run: RunId, row: &AcceptedCatalog) -> Result<PinnedFileBundle> {
    let manifest: NativeManifest = serde_json::from_str(&row.manifest_json)?;
    ensure!(
        manifest.run_id == run
            && manifest.schema_version == 1
            && sha256_hex(row.manifest_json.as_bytes()) == row.manifest_sha256,
        "p114_file_accepted_manifest_integrity"
    );
    let path = Path::new(&row.export_root).join(catalog_relative(run, &row.manifest_sha256));
    let directory = open_directory(&path)?;
    let raw = read_regular_at(&directory, "manifest.json", MAX_MANIFEST_BYTES)?;
    ensure!(
        raw == row.manifest_json.as_bytes(),
        "p114_file_catalog_manifest_integrity"
    );
    let pinned = PinnedFileBundle {
        run_id: run,
        generation: row.generation,
        stage_execution_id: manifest.settling_stage_execution_id,
        agent_execution_id: Some(manifest.settling_agent_execution_id),
        hashes: manifest.hashes,
        directory: Arc::new(directory),
        sizes: manifest.sizes,
    };
    for name in NAMES {
        pinned.read(name)?;
    }
    Ok(pinned)
}

fn load_pointer(base: &File) -> Result<NativePointer> {
    serde_json::from_slice(&read_regular_at(base, "current.json", MAX_MANIFEST_BYTES)?)
        .context("p114_file_pointer_integrity")
}

pub async fn pin_runtime_at(
    pool: &PgPool,
    run: RunId,
    frontier: i64,
) -> Result<Option<PinnedFileBundle>> {
    pin_from_catalog(run, frontier, |through| accepted_at(pool, run, through)).await
}

async fn pin_from_catalog<F>(
    run: RunId,
    frontier: i64,
    catalog: impl Fn(i64) -> F,
) -> Result<Option<PinnedFileBundle>>
where
    F: std::future::Future<Output = Result<Option<AcceptedCatalog>>>,
{
    let Some(row) = catalog(frontier).await? else {
        return Ok(None);
    };
    let root = row.export_root.clone();
    let pointer = workflow_outputs::scoped_body_read::native_file(move || {
        let base = open_directory(&catalog_base(Path::new(&root), run))?;
        load_pointer(&base).context("p114_file_export_pending")
    })
    .await?;
    ensure!(
        pointer.generation >= row.generation,
        "p114_file_export_pending"
    );
    let pointer_row = if pointer.generation == row.generation {
        None
    } else {
        Some(
            catalog(pointer.generation)
                .await?
                .context("p114_file_pointer_not_accepted")?,
        )
    };
    let release = pointer_row.as_ref().unwrap_or(&row);
    ensure!(
        pointer.generation == release.generation
            && pointer.manifest_sha256 == release.manifest_sha256,
        "p114_file_pointer_not_accepted"
    );
    let pinned = workflow_outputs::scoped_body_read::native_file(move || pin_catalog(run, &row)).await?;
    Ok(Some(pinned))
}

async fn publish(pool: &PgPool, run: RunId, row: AcceptedCatalog) -> Result<()> {
    let base = open_directory(&catalog_base(Path::new(&row.export_root), run))?;
    let _lock = export_lock(&base)?;
    let newest = accepted_at(pool, run, i64::MAX)
        .await?
        .context("p114_file_publication_missing")?;
    if newest.generation > row.generation {
        // A subsequent acceptance is responsible for repairing its own pointer.
        return Ok(());
    }
    ensure!(
        newest.generation == row.generation
            && newest.export_root == row.export_root
            && newest.manifest_sha256 == row.manifest_sha256,
        "p114_file_publication_drift"
    );
    pin_catalog(run, &row)?;
    let expected = NativePointer {
        generation: row.generation,
        manifest_sha256: row.manifest_sha256,
    };
    if !load_pointer(&base).is_ok_and(|pointer| pointer == expected) {
        write_pointer_value(&base, &expected)?;
    }
    if row.published_at.is_none() {
        let mut tx =
            db::writer::begin_repository_transaction(pool, "workflow_outputs.file_publish").await?;
        sqlx::query(
            "UPDATE p114_native_file_bundles SET published_at=$1 WHERE run_id=$2 AND generation=$3
               AND manifest_sha256=$4 AND published_at IS NULL",
        )
        .bind(chrono::Utc::now())
        .bind(run.to_string())
        .bind(expected.generation)
        .bind(&expected.manifest_sha256)
        .execute(&mut **tx)
        .await?;
        tx.commit().await?;
    }
    Ok(())
}

pub async fn publish_prepared(
    pool: &PgPool,
    prepared: &PreparedFileBundle,
    generation: i64,
) -> Result<()> {
    let run = prepared.manifest.run_id;
    let row = accepted_at(pool, run, generation)
        .await?
        .context("p114_file_publication_missing")?;
    ensure!(
        row.generation == generation && row.manifest_sha256 == prepared.manifest_sha256,
        "p114_file_publication_drift"
    );
    publish(pool, run, row).await
}

pub async fn recover_runtime_exports(pool: &PgPool) -> Result<()> {
    for run in accepted_runs(pool).await? {
        if let Some(row) = accepted_at(pool, run, i64::MAX).await? {
            // A staged catalog is fsynced before acceptance. A missing or
            // corrupt catalog therefore stays fail-closed for this run.
            if let Err(error) = publish(pool, run, row).await {
                tracing::warn!(%run, %error, "P114 file export remains held");
            }
        }
    }
    Ok(())
}

/// A pending/corrupt export cannot be bypassed by a concurrently claimed
/// AdvanceRun. Repair is idempotent and uses only accepted durable authority.
pub async fn ensure_runtime_export(pool: &PgPool, run: RunId) -> Result<()> {
    if let Some(row) = accepted_at(pool, run, i64::MAX).await? {
        publish(pool, run, row).await?;
        pin_runtime_at(pool, run, i64::MAX).await?
            .context("p114_file_export_pending")?;
    }
    Ok(())
}

/// A broker uses only the input pinned to this live scope. The pointer and
/// accepted catalog checks are identical to the artifact reader's checks.
pub(crate) async fn read_scoped_input(
    input: &db::repos::execution_source_scopes::ScopedInput<'_>,
) -> Result<workflow_outputs::OutputVersion> {
    let source = input.source();
    if NAMES.contains(&source.name.as_str()) {
        if let Some(bundle) = pin_from_catalog(
            source.run_id, source.producing_generation, |through| input.catalog(through),
        ).await? {
            let record = input.metadata().await?;
            return workflow_outputs::scoped_body_read::native_file(move || {
                record_from_pin(record, &bundle)
            }).await;
        }
    }
    input.contents().await
}

/// Resolve exact artifact-index versions against the native file export,
/// when the generation belongs to the file experiment.
pub async fn read_artifact_uri(
    pool: &PgPool,
    run: RunId,
    uri: &str,
) -> Result<db::repos::workflow_outputs::OutputVersion> {
    let (generation, name) = workflow_outputs::artifact_key(run, uri)?;
    if NAMES.contains(&name) {
        if let Some(bundle) = pin_runtime_at(pool, run, generation).await? {
            let record = workflow_outputs::read_at_metadata(pool, run, name, generation)
                .await?
                .filter(|record| record.generation == generation)
                .context("p114_file_catalog_and_index_diverge")?;
            return workflow_outputs::scoped_body_read::native_file(move || {
                record_from_pin(record, &bundle)
            })
            .await;
        }
    }
    workflow_outputs::read_artifact_uri(pool, run, uri).await
}

pub(crate) fn record_from_pin(
    mut record: db::repos::workflow_outputs::OutputVersion,
    pin: &PinnedFileBundle,
) -> Result<db::repos::workflow_outputs::OutputVersion> {
    ensure!(
        record.generation == pin.generation
            && record.stage_execution_id == pin.stage_execution_id
            && record.agent_execution_id == pin.agent_execution_id
            && pin.hashes().get(&record.name) == Some(&record.sha256),
        "p114_file_catalog_and_index_diverge"
    );
    record.content = pin.read(&record.name)?;
    Ok(record)
}
