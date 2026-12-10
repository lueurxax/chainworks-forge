use db::repos::review_context_admission::{RuntimeLaneProof, ShadowResult};
use domain::{ids::RunId, review_context::SourceReference};
use serde_json::json;

pub fn lane(transport: &str) -> RuntimeLaneProof {
    let run = RunId::new();
    let sources: Vec<_> = (0..7)
        .map(|index| SourceReference {
            run_id: run,
            name: format!("input-{index}"),
            producing_generation: 1,
            source_sha256: "a".repeat(64),
        })
        .collect();
    let projection = json!({"sources":sources,"review_obligation_schema_version":1,"obligations":[],"avg_score":8.7,"min_score":8.0,"blocker_count":1,"transition":"refine_proposal"});
    let mut shadow = ShadowResult {
        shadow_id: uuid::Uuid::new_v4().to_string(),
        shadow_sha256: String::new(),
        run_id: run,
        review_pass_id: "pass-1".into(),
        status: "pass".into(),
        decision: "release".into(),
        mismatch_dimensions: vec![],
        access_verified: true,
        admission_revision: 1,
        expected_projection: projection.clone(),
        actual_projection: projection,
    };
    shadow.shadow_sha256 = db::evidence_spool::sha256_hex(&serde_json::to_vec(&shadow).unwrap());
    RuntimeLaneProof {
        tested_build: Some(
            db::repos::review_context_admission::NativeBuild::capture(cfg!(debug_assertions))
                .unwrap(),
        ),
        schema_version: "review_context_gate_runtime_v1".into(),
        transport: transport.into(),
        status: "pass".into(),
        decision: "release".into(),
        run_id: run,
        review_pass_id: shadow.review_pass_id.clone(),
        shadow_id: shadow.shadow_id.clone(),
        shadow_sha256: shadow.shadow_sha256.clone(),
        admission_revision: 1,
        ordinary_input_count: 7,
        split_input_count: 8,
        initial_normalizer: true,
        source_restored: transport == "versioned_api",
        scope_count: 1,
        shadow_result: shadow.clone(),
        source_refs: sources,
        shadow_results: vec![shadow],
    }
}
