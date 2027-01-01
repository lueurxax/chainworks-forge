//! Installed historical inputs are prompt context, never active output authority.
use anyhow::{ensure, Context, Result};
use db::repos::{run_continuation_inputs::InstalledInput, run_continuations};
use domain::{ run::Run, run_carry_forward::{ContentDigest, EntryRole, MAX_CARRIED_INPUTS}, };
use sqlx::PgPool;
use std::{ collections::BTreeMap, path::{Path, PathBuf}, time::Duration, };
use workflow::plan::{CompiledTask, RunPlan};

use super::{ manifest::{read_manifest, InputProvenanceV1},
    records, };

const MAX_CONTEXT_BYTES: u64 = 64 * 1024 * 1024;
const SEED: &str = "proposal_current";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputOrigin { ExecutionSeed, ReferenceOnly, ProviderOutput, ApprovalSnapshot, }

#[derive(Debug, Clone)]
pub struct ResolvedInput {
    pub name: String,
    pub content: String,
    pub display_path: String,
    pub origin: InputOrigin,
    pub artifact_id: Option<domain::ids::ArtifactId>,
}

/// `None` is an explicit missing ordinary input, not permission for file fallback.
#[derive(Debug)]
pub struct TaskInputs { pub inputs: BTreeMap<String, Option<ResolvedInput>>, pub references: Vec<ResolvedInput>, }

/// Batch history as lossless JSON so each reference does not consume a prompt
/// manifest entry. The existing ACP snapshot publisher seals and hashes each batch.
pub(crate) fn reference_prompt_sources(references: &[ResolvedInput],) -> Result<Vec<(String, String, String)>> {
    use domain::run_carry_forward::MAX_REFERENCE_ARTIFACTS;
    ensure!(references.len() <= MAX_REFERENCE_ARTIFACTS, "continuation_budget_exceeded: reference inputs");
    let envelope = |records: Vec<serde_json::Value>| {
        serde_json::json!({ "schema_version":"carry_forward_reference_context_v1", "authority":"none", "references":records })
    };
    let empty_bytes = serde_json::to_vec(&envelope(Vec::new()))?.len();
    let mut batch = Vec::new();
    let mut batch_bytes = empty_bytes;
    let mut sources = Vec::new();
    let mut total = 0_u64;
    let mut raw_total = 0_u64;
    let flush = |batch: &mut Vec<serde_json::Value>,
                 sources: &mut Vec<(String, String, String)>,
                 total: &mut u64|
     -> Result<()> {
        if !batch.is_empty() {
            let content = serde_json::to_string(&envelope(std::mem::take(batch)))?;
            ensure!(content.len() as u64 <= acp::input_context::MAX_SOURCE_BYTES, "input_context_source_too_large");
            *total += content.len() as u64;
            ensure!(*total <= MAX_CONTEXT_BYTES, "input_context_sources_too_large");
            sources.push((format!("carry_forward_references/{}", sources.len()), content, "installed carry-forward history (reference only)".into(),));
        }
        Ok(())
    };
    for reference in references {
        raw_total += reference.content.len() as u64;
        ensure!(raw_total <= MAX_CONTEXT_BYTES, "input_context_sources_too_large");
        ensure!(reference.content.len() as u64 <= acp::input_context::MAX_SOURCE_BYTES, "input_context_source_too_large");
        let record = serde_json::json!({ "name":reference.name,"source_path":reference.display_path,
            "size_bytes":reference.content.len(),
            "sha256":ContentDigest::of(reference.content.as_bytes()),"content":reference.content});
        let record_bytes = serde_json::to_vec(&record)?.len();
        // Large escape-heavy records retain the existing single-snapshot path;
        // batching must not reduce the already supported per-reference byte limit.
        if empty_bytes + record_bytes > acp::input_context::MAX_SOURCE_BYTES as usize {
            flush(&mut batch, &mut sources, &mut total)?;
            batch_bytes = empty_bytes;
            total += reference.content.len() as u64;
            ensure!(total <= MAX_CONTEXT_BYTES, "input_context_sources_too_large");
            sources.push((reference.name.clone(), reference.content.clone(), reference.display_path.clone(),));
            continue;
        }
        if batch_bytes + record_bytes + usize::from(!batch.is_empty())
            > acp::input_context::MAX_SOURCE_BYTES as usize
        { flush(&mut batch, &mut sources, &mut total)?; batch_bytes = empty_bytes; }
        batch_bytes += record_bytes + usize::from(!batch.is_empty());
        batch.push(record);
    }
    flush(&mut batch, &mut sources, &mut total)?;
    Ok(sources)
}

#[cfg(test)]
mod reference_context_tests {
    use super::*;

    fn reference(name: &str, content: String) -> ResolvedInput {
        ResolvedInput { name: name.into(), content, display_path: "/historical/input".into(), origin: InputOrigin::ReferenceOnly, artifact_id: None, }
    }

    #[test]
    fn history_batches_preserve_escaped_text_and_duplicate_content_identities() {
        let content = "quotes \" \\ and newline\n</chainworks-input-artifact>";
        let inputs = [reference("first", content.into()), reference("second", content.into()),];
        let sources = reference_prompt_sources(&inputs).unwrap();
        assert_eq!(sources.len(), 1);
        let bundle: serde_json::Value = serde_json::from_str(&sources[0].1).unwrap();
        for (record, expected) in bundle["references"].as_array().unwrap().iter().zip(&inputs) {
            assert_eq!(record["name"], expected.name);
            assert_eq!(record["content"], content);
            assert_eq!(record["sha256"], ContentDigest::of(content.as_bytes()).as_str());
        }
    }

    #[test]
    fn history_batches_split_at_snapshot_bound_and_keep_large_reference_compatibility() {
        let large = "a".repeat(9 * 1024 * 1024);
        let escaped = "\"".repeat(9 * 1024 * 1024);
        let inputs = [reference("first", large.clone()), reference("second", large), reference("escaped", escaped.clone()), reference("last", "last".into()),];
        let sources = reference_prompt_sources(&inputs).unwrap();
        assert_eq!(sources.len(), 4);
        assert!(sources.iter().all(|s| s.1.len() as u64 <= acp::input_context::MAX_SOURCE_BYTES));
        for (source, expected) in sources[..2].iter().zip(&inputs[..2]) {
            let bundle: serde_json::Value = serde_json::from_str(&source.1).unwrap();
            assert_eq!(bundle["references"][0]["content"], expected.content);
        }
        assert_eq!(sources[2], ("escaped".into(), escaped, "/historical/input".into()));
        let bundle: serde_json::Value = serde_json::from_str(&sources[3].1).unwrap();
        assert_eq!(bundle["references"][0]["name"], "last");
    }
}

#[cfg(test)]
mod skipped_output_tests {
    use super::skipped_output;

    #[test]
    fn only_outputs_of_states_before_the_review_are_skipped() {
        let examples = concat!(env!("CARGO_MANIFEST_DIR"), "/../../../examples");
        let catalog = format!("{examples}/agents/agents.yaml");
        let plan = workflow::compiler::compile_for_new_run_v1(
            &format!("{examples}/workflows/workflow.yaml"),
            &catalog,
        )
        .unwrap()
        .into_plan();
        // An ordinary run starts at the idea and must deliver its own brief.
        assert!(!skipped_output(&plan, "idea_brief"));
        let successor = workflow::carry_forward::freeze_continuation_target_v1(plan, &catalog)
            .unwrap()
            .plan;
        assert!(skipped_output(&successor, "idea_brief"));
        for required in ["proposal_current", "score_lift_backlog", "approved_proposal", "typo"] {
            assert!(!skipped_output(&successor, required), "{required}");
        }
    }
}

#[derive(Debug)]
pub enum OutputResolution { OrdinaryRun, Missing, Output(ResolvedInput), }

async fn incoming(pool: &PgPool, run: &Run) -> Result<Option<run_continuations::Continuation>> {
    let ids: Vec<String> = sqlx::query_scalar("SELECT operation_id FROM run_continuations WHERE reserved_successor_run_id=$1 LIMIT 2",).bind(run.id.to_string())
    .fetch_all(pool).await?;
    ensure!(ids.len() <= 1, "artifact_provenance_invalid: incoming operation");
    let Some(id) = ids.first() else { return Ok(None); };
    let op = run_continuations::find(pool, id).await?.context("artifact_provenance_invalid: operation missing")?;
    ensure!(
        op.phase == "activated"
            && op.successor_run_id.as_deref() == Some(run.id.to_string().as_str())
            && op.idea_id == run.idea_id.to_string(),
        "artifact_provenance_invalid: input not activated");
    Ok(Some(op))
}

fn metadata_root(run: &Run) -> Result<PathBuf> {
    let path = Path::new(run.chainworks_meta_root.as_deref().context("artifact_provenance_invalid: metadata root")?,);
    Ok(if path.is_absolute() { path.into() } else { Path::new(&run.workspace_root).join(path) })
}

/// The body of an installed input and the address its readers are shown.
async fn installed_content(pool: &PgPool, provenance: &InputProvenanceV1) -> Result<(String, String)> {
    let address = provenance.source_path().to_string_lossy().into_owned();
    Ok((records::carried(pool, provenance).await?.content, address))
}

/// The newest accepted version of a successor's own document.
async fn accepted_record(pool: &PgPool, run: &Run, name: &str) -> Result<Option<ResolvedInput>> {
    let snapshot = crate::workflow_records::ReadSnapshot::pin_latest(pool, run.id).await?;
    let Some(record) = snapshot.read(pool, name).await? else {
        return Ok(None);
    };
    let uri = format!(
        "chainworks://runs/{}/workflow-outputs/{}/{name}",
        run.id, record.generation
    );
    let (origin, artifact_id) = match (name, &record.agent_execution_id) {
        ("approved_proposal", _) => (
            InputOrigin::ApprovalSnapshot,
            Some(approved_record(pool, run, &record, &uri).await?),
        ),
        (SEED, None) => (InputOrigin::ExecutionSeed, None),
        _ => (InputOrigin::ProviderOutput, None),
    };
    Ok(Some(ResolvedInput {
        name: name.into(),
        content: record.content,
        display_path: uri,
        origin,
        artifact_id,
    }))
}

/// The frozen record counts only for the consumed grant of this exact proposal.
async fn approved_record(
    pool: &PgPool,
    run: &Run,
    record: &db::repos::workflow_outputs::OutputVersion,
    uri: &str,
) -> Result<domain::ids::ArtifactId> {
    let proof = Box::pin(super::approval::consumed_entry_evidence(pool, run.id))
        .await?
        .context("stale_approval_binding: snapshot authority")?;
    let op = incoming(pool, run)
        .await?
        .context("artifact_provenance_invalid: snapshot operation")?;
    let manifest = read_manifest(&op).await?;
    let id: Option<String> = sqlx::query_scalar(
        "SELECT id FROM artifacts WHERE run_id=$1 AND file_path=$2 AND name='approved_proposal' AND agent_id='system'
         AND provider='control_plane' AND is_pinned=1 AND agent_execution_id IS NULL AND stage_id=$3 AND checksum_sha256=$4",
    )
    .bind(run.id.to_string())
    .bind(uri)
    .bind(&manifest.target.profile.preparation_state)
    .bind(&record.sha256)
    .fetch_optional(pool)
    .await?;
    ensure!(
        record.agent_execution_id.is_none()
            && ContentDigest::of(record.content.as_bytes()) == proof.proposal_sha256,
        "artifact_provenance_invalid: approval snapshot binding"
    );
    id.context("artifact_provenance_invalid: approval snapshot binding")?
        .parse()
        .map_err(Into::into)
}

/// Accept the verified seed as the successor's first proposal record, so its
/// fresh review has an exact version. Provider versions supersede it.
/// Returns false for an ordinary run, which must produce its own proposal.
pub(crate) async fn install_seed_record(
    pool: &PgPool,
    run: &Run,
    plan: &RunPlan,
    stage: &domain::stage::StageExecution,
    expected_generation: i64,
) -> Result<bool> {
    use db::repos::workflow_outputs::{self, CommitOutputs};
    let Some(op) = incoming(pool, run).await? else {
        return Ok(false);
    };
    let seed = resolve_execution_input(pool, run, plan, SEED)
        .await?
        .context("artifact_provenance_invalid: execution seed missing")?;
    let outputs = BTreeMap::from([(SEED.to_owned(), seed.content)]);
    let (stage_id, key) = (stage.id.to_string(), format!("carry-forward:{}:seed", op.operation_id));
    let request = CommitOutputs {
        run_id: run.id,
        stage_execution_id: &stage_id,
        agent_execution_id: None,
        expected_generation,
        idempotency_key: &key,
        inputs: &[],
        outputs: &outputs,
    };
    let prepared = workflow_outputs::prepare(pool, &request).await?;
    let mut tx = db::writer::begin_repository_transaction(pool, "workflow_outputs.commit").await?;
    let generation = workflow_outputs::commit_prepared_tx(&mut tx, &prepared).await?;
    let listed = crate::contracts::DeclaredOutput {
        output_name: SEED.into(),
        target_path: format!("chainworks://runs/{}/workflow-outputs/{generation}/{SEED}", run.id),
        schema: None,
        reuse_policy: None,
        companion_output_name: None,
        companion_path: None,
    };
    crate::workflow_records::index_accepted(&mut tx, &request, generation, &[listed]).await?;
    tx.commit().await?;
    Ok(true)
}

/// The accepted inputs of one API task, with the installed history of a
/// continued run beside them.
pub(crate) async fn task_records(
    pool: &PgPool,
    run: &Run,
    plan: &RunPlan,
    generation: i64,
    names: &[String],
    task: &str,
) -> Result<Vec<acp::input_context::WorkflowInput>> {
    let Some(context) = tokio::time::timeout(
        Duration::from_secs(120),
        collect_inputs(pool, run, plan, &[], true),
    )
    .await
    .context("continuation_budget_exceeded: input deadline")??
    else {
        return crate::workflow_records::inputs(pool, run.id, generation, names, task).await;
    };
    let names: Vec<_> = names.iter().filter(|name| !skipped_output(plan, name)).cloned().collect();
    let mut records =
        crate::workflow_records::inputs(pool, run.id, generation, &names, task).await?;
    for (name, content, _) in reference_prompt_sources(&context.references)? {
        records.push(acp::input_context::WorkflowInput {
            name,
            generation,
            sha256: db::evidence_spool::sha256_hex(content.as_bytes()),
            content,
        });
    }
    Ok(records)
}

/// A successor starts at its review. Outputs of the states before it are
/// historical at most, and no later state can supply them.
fn skipped_output(plan: &RunPlan, name: &str) -> bool {
    let mut pending = vec![plan.initial_state.as_str()];
    let mut reachable = std::collections::BTreeSet::new();
    while let Some(id) = pending.pop() {
        if let Some(state) = plan.states.get(id).filter(|_| reachable.insert(id)) {
            pending.extend(state.transitions.iter().map(|next| next.to.as_str()));
        }
    }
    let mut producers = plan.states.iter().filter(|(_, state)| {
        state.tasks.iter().chain(&state.post_approval_tasks)
            .any(|task| task.outputs.iter().any(|output| output == name))
    }).peekable();
    producers.peek().is_some() && producers.all(|(id, _)| !reachable.contains(id.as_str()))
}

/// Only a validated successor output or freshly bound engine approval snapshot
/// can satisfy filesystem-based predicates. Seeds and references cannot.
pub async fn output_for_predicate(pool: &PgPool, run: &Run, name: &str,) -> Result<OutputResolution> {
    if incoming(pool, run).await?.is_none() { return Ok(OutputResolution::OrdinaryRun); }
    Ok(match accepted_record(pool, run, name).await? { Some(input) if input.origin != InputOrigin::ExecutionSeed => {
            OutputResolution::Output(input)
        }
        _ => OutputResolution::Missing, })
}

/// Collect verified bytes before synchronous prompt construction. No DB writes,
/// output publication, historical schema reinterpretation, or approval reuse.
pub async fn resolve_task_inputs(pool: &PgPool, run: &Run, plan: &RunPlan, task: &CompiledTask,) -> Result<Option<TaskInputs>> {
    tokio::time::timeout(Duration::from_secs(120), collect_inputs(pool, run, plan, &task.inputs, true),).await
    .context("continuation_budget_exceeded: input deadline")?
}

/// Read a continuation's installed logical input: validated successor output
/// first, then an installed execution seed. References never satisfy this lookup.
/// Ordinary runs and missing inputs return None; this is not predicate authority.
pub async fn resolve_execution_input(pool: &PgPool, run: &Run, plan: &RunPlan, logical_name: &str,) -> Result<Option<ResolvedInput>> {
    let names = [logical_name.to_owned()];
    let Some(mut context) = tokio::time::timeout(Duration::from_secs(120), collect_inputs(pool, run, plan, &names, false),).await
    .context("continuation_budget_exceeded: input deadline")??
    else { return Ok(None); };
    Ok(context.inputs.remove(logical_name).flatten())
}

async fn collect_inputs(pool: &PgPool, run: &Run, plan: &RunPlan, names: &[String], include_references: bool,) -> Result<Option<TaskInputs>> {
    let Some(op) = incoming(pool, run).await? else { return Ok(None); };
    let manifest = read_manifest(&op).await?;
    ensure!(
        manifest.successor.id == run.id
            && manifest.successor.idea_id == run.idea_id
            && manifest.successor.chainworks_meta_root == run.chainworks_meta_root
            && manifest.successor.workspace_root == run.workspace_root
            && manifest.successor.worktree_root == run.worktree_root
            && manifest.target.plan.workflow_snapshot_hash == plan.workflow_snapshot_hash
            && manifest.target.plan.catalog_snapshot_hash == plan.catalog_snapshot_hash,
        "artifact_provenance_invalid: successor binding");
    let rows: Vec<InstalledInput> = sqlx::query_as("SELECT i.* FROM run_continuation_inputs i WHERE operation_id=$1 AND successor_run_id=$2 AND installed=1 ORDER BY ordinal LIMIT $3")
        .bind(&op.operation_id).bind(run.id.to_string()).bind((MAX_CARRIED_INPUTS + 1) as i64).fetch_all(pool).await?;
    ensure!(!rows.is_empty() && rows.len() <= MAX_CARRIED_INPUTS && rows.len() == manifest.inputs.len(), "artifact_provenance_invalid: installed input set");
    let root = metadata_root(run)?;
    ensure!(root == manifest.workspace.metadata_root, "artifact_provenance_invalid: metadata binding");
    let mut context = TaskInputs { inputs: BTreeMap::new(), references: vec![], };
    let mut total = 0usize;
    for name in names {
        if plan.artifact_paths.contains_key(name) {
            let input = accepted_record(pool, run, name).await?;
            total += input.as_ref().map_or(0, |input| input.content.len());
            ensure!(total as u64 <= MAX_CONTEXT_BYTES, "input_context_sources_too_large");
            context.inputs.insert(name.clone(), input);
        }
    }
    for ((row, descriptor), provenance) in rows.iter().zip(&manifest.inputs).zip(&manifest.input_provenance)
    {
        ensure!(
            row.input_id == descriptor.input_id.to_string()
                && row.ordinal == descriptor.ordinal as i64
                && row.source_kind == descriptor.source_kind
                && row.source_id == descriptor.source_id.to_string()
                && row.source_run_id == descriptor.source_run_id.to_string()
                && row.source_run_id == op.source_run_id
                && row.original_artifact_id == descriptor.original_artifact_id.to_string()
                && row.source_schema == descriptor.source_schema
                && ContentDigest::from_sha256_hex(&row.content_sha256)?
                    == descriptor.content_sha256
                && row.target_logical_name == descriptor.target_logical_name
                && row.target_relative_path == descriptor.target_relative_path
                && serde_json::from_str::<serde_json::Value>(&row.historical_relation_json)?
                    == descriptor.historical_relation
                && provenance.input_id == descriptor.input_id,
            "artifact_provenance_invalid: installed descriptor changed");
        let origin = match descriptor.role {
            EntryRole::ExecutionSeed => {
                ensure!(
                    row.role == "execution_seed" && row.target_logical_name == "proposal_current",
                    "artifact_provenance_invalid: seed path");
                InputOrigin::ExecutionSeed
            }
            EntryRole::ReferenceOnly => {
                ensure!(
                    row.role == "reference_only"
                        && row.target_relative_path
                            == format!("carry-forward/references/{}/content", row.input_id),
                    "artifact_provenance_invalid: reference namespace");
                InputOrigin::ReferenceOnly
            }
            _ => anyhow::bail!("artifact_provenance_invalid: installed role"), };
        if names.contains(&row.target_logical_name)
            && origin == InputOrigin::ExecutionSeed
            && context.inputs.get(&row.target_logical_name).is_none_or(Option::is_none)
        {
            let (content, display_path) =
                installed_content(pool, provenance).await?;
            let input = ResolvedInput { name: row.target_logical_name.clone(),
                content,
                display_path, origin, artifact_id: None, };
            total += input.content.len();
            context.inputs.insert(row.target_logical_name.clone(), Some(input));
        }
        if origin == InputOrigin::ReferenceOnly && include_references {
            let (content, display_path) =
                installed_content(pool, provenance).await?;
            total += content.len();
            context.references.push(ResolvedInput { name: format!("carry_forward_reference/{}/{}", row.input_id, row.target_logical_name),
                content, display_path, origin, artifact_id: None, });
        }
        ensure!(total as u64 <= MAX_CONTEXT_BYTES, "input_context_sources_too_large");
    }
    let again = incoming(pool, run).await?.context("artifact_provenance_invalid: input operation disappeared")?;
    ensure!(again.version == op.version && again.manifest_sha256 == op.manifest_sha256, "artifact_provenance_invalid: input operation changed");
    Ok(Some(context))
}
