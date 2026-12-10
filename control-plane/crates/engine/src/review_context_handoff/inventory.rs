//! An ID identifies one definition within one selected output. Reviewer index
//! arrays may repeat that ID with a short summary or as a bare reference.
use super::InputRef;
use anyhow::{ensure, Result};
use serde_json::{json, Value};
use std::collections::BTreeMap;

#[derive(Default)]
struct Occurrences {
    definitions: Vec<String>,
    summaries: Vec<String>,
    reference: Option<String>,
}

fn issue_collection(key: &str) -> bool {
    matches!(
        key,
        "issues"
            | "blocking_issues"
            | "non_blocking_issues"
            | "required_changes"
            | "blocking_required_changes"
            | "advisory_follow_ups"
    )
}

fn string_ids(text: &str) -> impl Iterator<Item = &str> {
    text.split(|c: char| !c.is_ascii_alphanumeric() && c != '-' && c != '_')
        .filter(|id| {
            (5..=128).contains(&id.len())
                && id.as_bytes()[0].is_ascii_alphabetic()
                && id.bytes().filter(|c| *c == b'-').count() >= 2
                && id.rsplit('-').next().is_some_and(|tail| {
                    !tail.is_empty() && tail.bytes().all(|c| c.is_ascii_digit())
                })
        })
}

fn visit(value: &Value, collection: &str, pointer: &str, ids: &mut BTreeMap<String, Occurrences>) {
    match value {
        Value::Object(object) => {
            if let Some(id) = object
                .get("issue_id")
                .or_else(|| {
                    issue_collection(collection)
                        .then(|| object.get("id"))
                        .flatten()
                })
                .and_then(Value::as_str)
            {
                let found = ids.entry(id.into()).or_default();
                if object
                    .keys()
                    .all(|key| matches!(key.as_str(), "id" | "issue_id"))
                    || (collection == "source_issue_ids"
                        && object
                            .keys()
                            .all(|key| matches!(key.as_str(), "issue_id" | "source")))
                {
                    found.reference.get_or_insert_with(|| pointer.into());
                } else if matches!(collection, "blocking_issues" | "non_blocking_issues")
                    && object.keys().all(|key| {
                        matches!(
                            key.as_str(),
                            "id" | "issue_id" | "summary" | "required_change"
                        )
                    })
                {
                    found.summaries.push(pointer.into());
                } else {
                    found.definitions.push(pointer.into());
                }
            }
            for (key, child) in object {
                let escaped = key.replace('~', "~0").replace('/', "~1");
                visit(child, key, &format!("{pointer}/{escaped}"), ids);
            }
        }
        Value::Array(values) => {
            for (index, child) in values.iter().enumerate() {
                visit(child, collection, &format!("{pointer}/{index}"), ids);
            }
        }
        Value::String(text) if issue_collection(collection) => {
            for id in string_ids(text) {
                ids.entry(id.into())
                    .or_default()
                    .reference
                    .get_or_insert_with(|| pointer.into());
            }
        }
        _ => {}
    }
}

pub(crate) fn source_issues(source: &InputRef, value: &Value) -> Result<Vec<Value>> {
    let mut ids = BTreeMap::new();
    visit(value, "", "", &mut ids);
    let mut result = Vec::with_capacity(ids.len());
    for (issue_id, found) in ids {
        let detailed = if found.definitions.is_empty() {
            &found.summaries
        } else {
            &found.definitions
        };
        ensure!(
            detailed.len() <= 1,
            "P113: ambiguous detailed definitions for issue {issue_id} in {}",
            source.name
        );
        let pointer = detailed
            .first()
            .or(found.reference.as_ref())
            .expect("inventoried occurrence");
        result.push(json!({"issue_id":issue_id,"source":source,"selector":{"type":"json_pointer","pointer":pointer}}));
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn review_context_issue_inventory_uses_one_definition_for_repeated_index_references() {
        let source = InputRef {
            name: "source".into(),
            producing_generation: 1,
            source_sha256: "a".repeat(64),
            stage_execution_id: "stage".into(),
            agent_execution_id: Some("reviewer".into()),
        };
        let mut body = json!({
            "issues":[{"id":"P113-DUP-001","summary":"Detailed blocker"}],
            "blocking_issues":[{"id":"P113-DUP-001","summary":"Index summary"}],
            "required_changes":["P113-DUP-001"]
        });
        let issues = source_issues(&source, &body).unwrap();
        assert_eq!(issues.len(), 1);
        assert_eq!(issues[0]["selector"]["pointer"], "/issues/0");
        body["issues"]
            .as_array_mut()
            .unwrap()
            .push(json!({"issue_id":"P113-DUP-001","summary":"Different obligation"}));
        assert!(source_issues(&source, &body)
            .unwrap_err()
            .to_string()
            .contains("ambiguous"));
    }
}
