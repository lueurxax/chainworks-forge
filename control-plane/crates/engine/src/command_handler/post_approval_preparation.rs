//! Advisory facts from a successful frozen-plan compilation, without command authority.
use super::{compile_run_plan_for_run, is_release_agent, Run, RunId};
use std::path::Path;
use std::sync::{Arc, OnceLock};
use tokio::sync::Semaphore;

const MAX_INPUT_BYTES: usize = 128 * 1024;
const MAX_PATH_BYTES: usize = 4096;
const MAX_PHYSICAL_COMPILATIONS: usize = 2;

#[derive(Clone, Copy)]
pub(super) struct Facts {
    pub(super) any: bool,
    pub(super) release: bool,
}

pub(super) struct Prepared {
    run_id: RunId,
    stage_id: String,
    workflow: String,
    catalog: String,
    workflow_hash: String,
    catalog_hash: String,
    catalog_path: String,
    manual_gate: bool,
    facts: Facts,
}

impl Prepared {
    /// A successful compile can select the grant transition, but the
    /// transaction still has to recheck these exact bytes and path.
    pub(super) fn plain_manual_gate(&self, run: RunId, stage: &str) -> Option<(&str,&str,&str)> {
        if self.run_id != run || self.stage_id != stage || !self.manual_gate
            || self.facts.any || stage == "state_9_blocker_boundary_approval"
        {
            return None;
        }
        let source: serde_json::Value = serde_json::from_str(&self.workflow).ok()?;
        // An immutable gate settles only with the decision that names its material.
        if source.pointer("/states")?.get(stage)?.get("presentation_contract").is_some() { return None; }
        (source.pointer("/workflow/execution/artifact_transport")?.as_str()? == "versioned_api")
            .then_some((&self.workflow,&self.catalog,&self.catalog_path))
    }

    /// Call only after the command's canonical transactional run/stage checks.
    pub(super) fn facts_for(&self, run: &Run, stage_id: &str) -> Option<Facts> {
        (self.run_id == run.id
            && self.stage_id == stage_id
            && run.workflow_snapshot_json.as_deref() == Some(self.workflow.as_str())
            && run.catalog_snapshot_json.as_deref() == Some(self.catalog.as_str())
            && run.workflow_snapshot_hash.as_deref() == Some(self.workflow_hash.as_str())
            && run.catalog_snapshot_hash.as_deref() == Some(self.catalog_hash.as_str())
            && run.agent_catalog_yaml_path.as_deref() == Some(self.catalog_path.as_str()))
        .then_some(self.facts)
    }
}

fn eligible(run: &Run, stage_id: &str) -> Option<()> {
    let path = run.agent_catalog_yaml_path.as_deref()?;
    // The compiler uses the parent as its base. Decline default, relative and
    // root-only paths so neither preparation nor reuse depends on process CWD.
    if path.len() > MAX_PATH_BYTES || !Path::new(path).parent().is_some_and(Path::is_absolute) {
        return None;
    }
    let inputs = [
        run.workflow_snapshot_json.as_deref()?,
        run.catalog_snapshot_json.as_deref()?,
        run.workflow_snapshot_hash.as_deref()?,
        run.catalog_snapshot_hash.as_deref()?,
        path,
        stage_id,
    ];
    let bytes = inputs
        .iter()
        .try_fold(0usize, |total, input| total.checked_add(input.len()))?;
    (bytes <= MAX_INPUT_BYTES).then_some(())
}

pub(super) async fn prepare(run: Arc<Run>, stage_id: &str) -> Option<Prepared> {
    eligible(&run, stage_id)?;
    static SLOTS: OnceLock<Arc<Semaphore>> = OnceLock::new();
    let permit = SLOTS
        .get_or_init(|| Arc::new(Semaphore::new(MAX_PHYSICAL_COMPILATIONS)))
        .clone()
        .acquire_owned()
        .await
        .ok()?;
    let stage_id = stage_id.to_owned();
    tokio::task::spawn_blocking(move || {
        // Cancellation drops the waiter, not this physical job. In particular,
        // retain the permit through the compiler's dedicated-thread join.
        let _physical = permit;
        let version =
            serde_json::from_str::<serde_json::Value>(run.catalog_snapshot_json.as_deref()?)
                .ok()?
                .get("catalog_snapshot_format_version")?
                .as_u64()?;
        if version != 2 {
            return None;
        }
        let plan = compile_run_plan_for_run(&run).ok()??;
        let state = plan.states.get(&stage_id)?;
        let facts = Facts {
            any: !state.post_approval_tasks.is_empty(),
            release: state
                .post_approval_tasks
                .iter()
                .any(|task| is_release_agent(&task.agent.agent_id)),
        };
        Some(Prepared {
            manual_gate: state.state_type.as_deref() == Some("manual_gate"),
            run_id: run.id,
            stage_id,
            workflow: run.workflow_snapshot_json.as_ref()?.clone(),
            catalog: run.catalog_snapshot_json.as_ref()?.clone(),
            workflow_hash: run.workflow_snapshot_hash.as_ref()?.clone(),
            catalog_hash: run.catalog_snapshot_hash.as_ref()?.clone(),
            catalog_path: run.agent_catalog_yaml_path.as_ref()?.clone(),
            facts,
        })
    })
    .await
    .ok()
    .flatten()
}

// Keep production helpers above the test-only tail used by source inventories.
#[cfg(not(test))]
#[inline(always)]
pub(super) fn observe_compile(_: RunId) {}

#[cfg(test)]
pub(super) fn observe_compile(
    run_id: RunId,
) -> super::post_approval_preparation_tests::CompileObservation {
    super::post_approval_preparation_tests::observe_compile(run_id)
}
