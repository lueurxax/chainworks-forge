use domain::agent::AgentOutputSettlement;
use domain::artifact_contracts::ActiveArtifactGenerationInput;
use domain::ids::{ArtifactId, RunId};

pub(super) fn artifact_generation(
    run_id: RunId,
    artifact_id: ArtifactId,
    generation_id: &str,
    contract_id: &str,
    canonical_path: &str,
    raw_status: &str,
) -> ActiveArtifactGenerationInput {
    ActiveArtifactGenerationInput {
        run_id,
        artifact_id,
        generation_id: generation_id.into(),
        contract_id: contract_id.into(),
        canonical_path: canonical_path.into(),
        raw_path: canonical_path.into(),
        raw_status: raw_status.into(),
        source_agent_execution_id: None,
        source_stage_execution_id: None,
        source_session_generation_id: None,
        source_work_item_id: None,
        supersedes_generation_id: None,
        output_settlement: AgentOutputSettlement::ValidOutputsFromCompletedExecution,
        partial: false,
        warnings: vec![],
    }
}

pub(super) fn prepush_generation(
    run_id: RunId,
    artifact_id: ArtifactId,
    generation_id: &str,
    status: &str,
) -> ActiveArtifactGenerationInput {
    artifact_generation(
        run_id,
        artifact_id,
        generation_id,
        "prepush_review_v1",
        "review/prepush.json",
        status,
    )
}
