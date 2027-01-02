//! Derive retry hints from the *already selected* draft and its frozen schema.
//! Never reflect the original provider error, an artifact path or a later draft.
use super::DeclaredOutput;
use crate::contracts::validate_output;
use acp::input_context::WorkflowInput;
use domain::validation::ValidationStatus;
use serde_json::{json, Value};

fn identifier(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
}

pub(crate) fn missing_fields(
    outputs: &[DeclaredOutput],
    inputs: &[WorkflowInput],
    source_stage: &str,
    source_execution: &str,
) -> Option<Value> {
    let mut failures = Vec::new();
    for input in inputs {
        let Some(name) = input.name.strip_prefix("retained_draft/") else {
            continue;
        };
        let Some(declared) = outputs.iter().find(|output| output.output_name == name) else {
            continue;
        };
        let Some(schema) = declared.schema.as_ref() else {
            continue;
        };
        if schema.required_fields.is_empty()
            || !identifier(name)
            || !identifier(&schema.contract_id)
        {
            continue;
        }
        let result = validate_output(name, input.content.as_bytes(), Some(schema));
        if result.status == ValidationStatus::Failed
            && !result.missing_fields.is_empty()
            && result.missing_fields.iter().all(|field| identifier(field))
        {
            failures.push(json!({
                "output_name": name,
                "contract_id": schema.contract_id,
                "sha256": input.sha256,
                "missing_fields": result.missing_fields,
            }));
        }
    }
    if failures.is_empty() {
        return None;
    }
    let diagnostic = json!({
        "source_stage_execution_id": source_stage,
        "source_agent_execution_id": source_execution,
        "failures": failures,
    });
    (diagnostic.to_string().len() <= 8192).then_some(diagnostic)
}

#[cfg(test)]
mod tests {
    use super::*;
    use workflow::plan::OutputSchema;

    #[test]
    fn p117_only_frozen_missing_field_names_reach_the_retry_binding() {
        let mut output = DeclaredOutput {
            output_name: "proposal_review".into(),
            target_path: "private".into(),
            schema: Some(OutputSchema {
                contract_id: "proposal_review_v1".into(),
                format: "json".into(),
                human_format: None,
                machine_format: Some("json".into()),
                validation_mode: Some("strict_structured".into()),
                normalized_artifact_name: None,
                raw_artifact_name: None,
                required_fields: vec!["summary".into(), "status".into()],
            }),
            reuse_policy: None,
            companion_output_name: None,
            companion_path: None,
        };
        let mut input = WorkflowInput {
            name: "proposal_review".into(),
            generation: 1,
            sha256: "a".repeat(64),
            content: r#"{"status":"untrusted /path"}"#.into(),
        };
        let check = |out: &DeclaredOutput, entry: &WorkflowInput| {
            missing_fields(
                std::slice::from_ref(out),
                std::slice::from_ref(entry),
                "stage",
                "execution",
            )
        };
        assert_eq!(check(&output, &input), None);
        input.name = "retained_draft/proposal_review".into();
        assert_eq!(
            check(&output, &input),
            Some(json!({
                "source_stage_execution_id": "stage",
                "source_agent_execution_id": "execution",
                "failures": [{
                    "contract_id":"proposal_review_v1", "output_name":"proposal_review",
                    "sha256":input.sha256, "missing_fields":["summary"]
                }]
            }))
        );
        input.content = r#"{"summary":"ok","status":"untrusted /path"}"#.into();
        assert_eq!(check(&output, &input), None);
        output.schema.as_mut().unwrap().required_fields = vec!["unsafe\nfield".into()];
        assert_eq!(check(&output, &input), None);
    }
}
