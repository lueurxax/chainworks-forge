//! Optional, tool-free model-experiment adapter to the real Rust validators.
//! This is an offline proving interface, not a daemon/API publication path.
use std::{collections::BTreeMap, path::PathBuf};

use anyhow::{Context, Result};
use db::repos::workflow_outputs::drafts::{
    apply_draft_operations, AmendDraft, AmendmentGrant, AmendmentScope, DraftBasis, DraftRevision,
};
use domain::validation::ValidationStatus;
use engine::{
    contracts::{self, CapturedOutput, DeclaredOutput},
    proposal_draft_repair, proposal_refinement, proposal_semantic_checks,
};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

const NAMES: [&str; 3] = [
    "proposal_current",
    "proposal_revision_summary",
    "proposal_feedback_coverage",
];

fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn replay(request: &Value) -> Result<Value> {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../..");
    let plan = workflow::compiler::compile(
        root.join("examples/workflows/full-mvp-live.yaml")
            .to_str()
            .unwrap(),
        root.join("examples/agents/agents.yaml").to_str().unwrap(),
    )?;
    let task = &plan.states["state_5_proposal_refined"].tasks[0];
    let outputs: BTreeMap<String, String> = serde_json::from_value(request["outputs"].clone())?;
    anyhow::ensure!(
        outputs.len() == 3 && NAMES.iter().all(|name| outputs.contains_key(*name)),
        "three outputs required"
    );
    let backlog = &request["backlog"];
    let basis = DraftBasis {
        run_id: request["run_id"].as_str().context("run_id")?.parse()?,
        source_stage_execution_id: "p114-experiment-source-stage".into(),
        source_agent_execution_id: "p114-experiment-source-execution".into(),
        task_name: "refine_proposal".into(),
        review_pass_id: backlog["review_pass_id"]
            .as_str()
            .context("review_pass_id")?
            .into(),
        input_generation: 0,
        input_hashes: BTreeMap::from([(
            "score_lift_backlog".into(),
            digest(&serde_json::to_vec(backlog)?),
        )]),
    };
    let hashes = outputs
        .iter()
        .map(|(name, bytes)| (name.clone(), digest(bytes.as_bytes())))
        .collect();
    let revision = DraftRevision {
        draft_revision_id: format!("experiment-{}", digest(&serde_json::to_vec(&outputs)?)),
        parent_revision_id: None,
        root_revision_id: "experiment-root".into(),
        basis,
        input_versions: BTreeMap::from([("score_lift_backlog".into(), 1)]),
        output_hashes: hashes,
        outputs: outputs.clone(),
        settling_stage_execution_id: "p114-experiment-stage".into(),
        settling_agent_execution_id: "p114-experiment-execution".into(),
    };
    let captured: Vec<_> = NAMES
        .iter()
        .map(|name| CapturedOutput {
            declared: DeclaredOutput {
                output_name: name.to_string(),
                target_path: format!("/private/tmp/p114-experiment/{name}"),
                schema: task.output_schemas.get(*name).cloned(),
                reuse_policy: None,
                companion_output_name: None,
                companion_path: None,
            },
            machine_bytes: Some(outputs[*name].as_bytes().to_vec()),
            companion_bytes: None,
        })
        .collect();
    let mut validation = contracts::validate_task_outputs(&captured);
    let coverage: Value = serde_json::from_str(&outputs["proposal_feedback_coverage"])?;
    let coverage_check = proposal_refinement::check_coverage(backlog, &coverage);
    let issues = &coverage_check.issues;
    if let Some(message) = issues.first() {
        if let Some(row) = validation
            .output_results
            .iter_mut()
            .find(|row| row.output_name == "proposal_feedback_coverage")
        {
            row.status = ValidationStatus::Failed;
            row.validation_error.get_or_insert_with(|| message.clone());
        }
    }
    let format_request = proposal_draft_repair::format_grant(
        &revision,
        &validation,
        "p114-experiment-stage",
        "p114-experiment-execution",
    );
    let semantic_checks = proposal_semantic_checks::evaluate(&revision, backlog);
    let semantic_request = semantic_checks
        .iter()
        .find(|entry| !entry.failures.is_empty())
        .and_then(|entry| {
            proposal_semantic_checks::grant(
                &revision,
                entry,
                "p114-experiment-stage",
                "p114-experiment-execution",
            )
        });
    let format_selected = format_request.is_some();
    let grant = format_request
        .or(semantic_request)
        .map(|request| AmendmentGrant {
            grant_id: format!("experiment-grant-{}", digest(request.defect_id.as_bytes())),
            request,
            parent_hashes: revision.output_hashes.clone(),
            markdown_old_sha256: None,
        });
    let prompt = grant
        .as_ref()
        .map(|grant| {
            let mut diagnostics: Vec<_> = validation
                .output_results
                .iter()
                .filter_map(|row| row.validation_error.clone())
                .collect();
            diagnostics.extend(issues.iter().cloned());
            if matches!(grant.request.scope, AmendmentScope::Bundle { .. }) {
                let check = semantic_checks
                    .iter()
                    .find(|entry| grant.request.defect_id.contains(&entry.issue_id))
                    .context("semantic check")?;
                proposal_semantic_checks::prompt(grant, check, &diagnostics)
            } else {
                proposal_draft_repair::repair_prompt(grant, &diagnostics)
            }
        })
        .transpose()?;
    if let Some(amendment) = request.get("amendment") {
        let grant = grant
            .as_ref()
            .context("no safely addressable format grant")?;
        let amendment: AmendDraft = serde_json::from_value(amendment.clone())?;
        let template: Value = serde_json::from_str(
            prompt
                .as_ref()
                .unwrap()
                .split("AMENDMENT_RESPONSE_TEMPLATE\n")
                .nth(1)
                .context("template")?,
        )?;
        let mut expected = template["CHAINWORKS_OUTPUT"]["proposal_draft_amendment"].clone();
        expected["operations"] = serde_json::to_value(&amendment.operations)?;
        anyhow::ensure!(
            serde_json::to_value(&amendment)? == expected,
            "amendment authority differs from exact grant template"
        );
        anyhow::ensure!(
            !amendment.operations.is_empty() && amendment.operations.len() <= 128,
            "bounded nonempty operations required"
        );
        let amended = apply_draft_operations(&outputs, grant, &amendment.operations)?;
        let mut next = request.clone();
        next.as_object_mut().unwrap().remove("amendment");
        next["outputs"] = serde_json::to_value(amended)?;
        let mut result = replay(&next)?;
        result["experiment_amendment_applied"] = json!(true);
        return Ok(result);
    }
    let mut revision_ids = Vec::new();
    for bytes in outputs.values() {
        let document: Value = serde_json::from_str(bytes)?;
        revision_ids.push(
            document
                .get("proposal_revision_id")
                .cloned()
                .context("proposal_revision_id")?,
        );
    }
    let revisions_match = revision_ids.windows(2).all(|pair| pair[0] == pair[1]);
    let structural_valid = issues.is_empty()
        && revisions_match
        && validation
            .output_results
            .iter()
            .all(|row| row.status != ValidationStatus::Failed);
    let known_checks_passed = semantic_checks
        .iter()
        .all(|entry| entry.failures.is_empty());
    Ok(json!({
        "acceptance_valid": structural_valid&&known_checks_passed,"structural_valid":structural_valid,"publishable_known_checks_passed":known_checks_passed,
        "output_validation": validation.output_results, "coverage_issues": issues, "coverage_counts": coverage_check.counts,
        "revision_ids_match": revisions_match,
        "output_hashes": revision.output_hashes, "outputs": outputs,
        "format_grant": if format_selected {grant.as_ref()}else{None}, "semantic_grant":if format_selected {None}else{grant.as_ref()},
        "repair_grant":grant,"semantic_checks":semantic_checks,"repair_prompt": prompt,
        "proof_scope":"compiled stock schemas and Rust coverage/grant/prompt helpers; production DB amendment/publication is proved by the separate P114 gate"
    }))
}

#[test]
fn p114_acceptance_external_replay() -> Result<()> {
    let Some(path) = std::env::var_os("CHAINWORKS_P114_ACCEPTANCE_REQUEST") else {
        return Ok(());
    };
    let request: Value = serde_json::from_slice(&std::fs::read(path)?)?;
    let response_path =
        std::env::var_os("CHAINWORKS_P114_ACCEPTANCE_RESPONSE").context("response path")?;
    let result = replay(&request)
        .map(|result| json!({"ok":true,"result":result}))
        .unwrap_or_else(|error| json!({"ok":false,"error":error.to_string()}));
    std::fs::write(response_path, serde_json::to_vec_pretty(&result)?)?;
    Ok(())
}

#[test]
fn p114_acceptance_replay_uses_real_grant_and_rejects_changed_authority() -> Result<()> {
    let coverage = json!({"proposal_revision_id":"r1","source_review_pass_id":"review-1","backlog_items_addressed":["B1"],"backlog_items_unresolved":[],"backlog_items_deferred":[],"backlog_items_disputed":[],"sections_changed":[],"factual_claims_added_or_corrected":[]});
    let mut request = json!({"run_id":"00000000-0000-0000-0000-000000000001", "backlog":{"review_pass_id":"review-1","source_proposal_artifact":"proposal.md","items":[{"id":"B1"}]},"outputs":{"proposal_current":"{\"proposal_revision_id\":\"r1\"}","proposal_revision_summary":"{\"proposal_revision_id\":\"r1\"}","proposal_feedback_coverage":coverage.to_string()}});
    let result = replay(&request)?;
    assert_eq!(result["acceptance_valid"], false);
    let prompt = result["repair_prompt"]
        .as_str()
        .context("missing field must be addressable")?;
    let template: Value = serde_json::from_str(
        prompt
            .split("AMENDMENT_RESPONSE_TEMPLATE\n")
            .nth(1)
            .unwrap(),
    )?;
    request["amendment"] = template["CHAINWORKS_OUTPUT"]["proposal_draft_amendment"].clone();
    let accepted = replay(&request)?;
    assert_eq!(accepted["acceptance_valid"], true);
    request["amendment"]["parent_revision_id"] = json!("stale");
    assert!(replay(&request).is_err());
    Ok(())
}

#[test]
fn p114_acceptance_replay_preserves_atomic_semantic_child_and_checks_all_outputs() -> Result<()> {
    let fixture: Value = serde_json::from_str(include_str!("fixtures/p114-semantic-checks.json"))?;
    let mut bundle = fixture["status_fixed"].clone();
    let coverage = bundle["proposal_feedback_coverage"]
        .as_object_mut()
        .unwrap();
    coverage.insert(
        "backlog_items_addressed".into(),
        fixture["backlog"]["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| row["id"].clone())
            .collect(),
    );
    for field in [
        "backlog_items_unresolved",
        "backlog_items_deferred",
        "backlog_items_disputed",
        "sections_changed",
    ] {
        coverage.insert(field.into(), json!([]));
    }
    coverage.insert(
        "notes".into(),
        json!("Proposed design; no runtime qualification claimed."),
    );
    let outputs: BTreeMap<_, _> = bundle
        .as_object()
        .unwrap()
        .iter()
        .map(|(key, value)| (key.clone(), value.to_string()))
        .collect();
    let mut request = json!({"run_id":"00000000-0000-0000-0000-000000000001","backlog":fixture["backlog"],"outputs":outputs});
    let before = replay(&request)?;
    assert_eq!(before["acceptance_valid"], false);
    assert!(before["format_grant"].is_null());
    assert!(!before["semantic_grant"].is_null());
    let mut amendment: Value = serde_json::from_str::<Value>(
        before["repair_prompt"]
            .as_str()
            .unwrap()
            .split("AMENDMENT_RESPONSE_TEMPLATE\n")
            .nth(1)
            .unwrap(),
    )?["CHAINWORKS_OUTPUT"]["proposal_draft_amendment"]
        .clone();
    let scopes = &before["semantic_checks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["issue_id"] == "P070-REL-R14-001")
        .unwrap()["allowed_paths"];
    let mut operations = Vec::new();
    for (name, paths) in scopes.as_object().unwrap() {
        for path in paths.as_array().unwrap() {
            let path = path.as_str().unwrap();
            operations.push(json!({"kind":"json","output_name":name,"op":"replace","path":path,"value":fixture["all_fixed"][name].pointer(path).unwrap()}));
        }
    }
    amendment["operations"] = json!(operations);
    request["amendment"] = amendment;
    let after = replay(&request)?;
    assert_eq!(after["acceptance_valid"], true);
    assert!(after["semantic_checks"]
        .as_array()
        .unwrap()
        .iter()
        .all(|row| row["failures"].as_array().unwrap().is_empty()));
    Ok(())
}
