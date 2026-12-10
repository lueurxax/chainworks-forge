use std::collections::BTreeSet;

use anyhow::{ensure, Result};
use domain::{ids::RunId, review_context::SourceReference};
use serde_json::Value;
use sqlx::SqliteConnection;

use crate::repos::review_context::verify_source_tx;

fn canonical(value: &Value) -> Result<Value> {
    Ok(match value {
        Value::Array(values) => {
            let mut values = values.iter().map(canonical).collect::<Result<Vec<_>>>()?;
            values.sort_by_cached_key(|value| serde_json::to_string(value).expect("JSON value"));
            ensure!(
                !values.windows(2).any(|pair| pair[0] == pair[1]),
                "duplicate projection member"
            );
            Value::Array(values)
        }
        Value::Object(object) => Value::Object(
            object
                .iter()
                .map(|(key, value)| Ok((key.clone(), canonical(value)?)))
                .collect::<Result<_>>()?,
        ),
        _ => value.clone(),
    })
}

fn normalize(projection: &Value, run: RunId) -> Result<Value> {
    let mut value = canonical(projection)?;
    let object = value
        .as_object_mut()
        .ok_or_else(|| anyhow::anyhow!("projection object required"))?;
    let obligations = object
        .get("obligations")
        .and_then(Value::as_array)
        .ok_or_else(|| anyhow::anyhow!("qualified obligations required"))?;
    let mut ids = BTreeSet::new();
    for obligation in obligations {
        let id = (
            obligation["source_review_pass_id"]
                .as_str()
                .filter(|v| !v.trim().is_empty()),
            obligation["item_id"]
                .as_str()
                .filter(|v| !v.trim().is_empty()),
            obligation["item_revision"].as_i64().filter(|v| *v > 0),
        );
        ensure!(
            id.0.is_some() && id.1.is_some() && id.2.is_some() && ids.insert(id),
            "invalid qualified obligation"
        );
        ensure!(
            obligation["required"].is_boolean()
                || (obligation.get("required") == Some(&Value::Null)
                    && obligation.get("historical_backlog_evidence").is_some()),
            "obligation role missing"
        );
        if let Some(id) = obligation.get("run_id") {
            ensure!(
                id.as_str() == Some(run.to_string().as_str()),
                "obligation run mismatch"
            );
        }
    }
    let sources = object
        .get("sources")
        .and_then(Value::as_array)
        .ok_or_else(|| anyhow::anyhow!("source references required"))?;
    for source in sources {
        let source: SourceReference = serde_json::from_value(source.clone())?;
        source.validate()?;
        ensure!(source.run_id == run, "source run mismatch");
    }
    for field in ["avg_score", "min_score"] {
        let score = object
            .get(field)
            .and_then(Value::as_f64)
            .filter(|v| v.is_finite())
            .ok_or_else(|| anyhow::anyhow!("score required"))?;
        object.insert(field.into(), serde_json::json!(score));
    }
    ensure!(
        object
            .get("blocker_count")
            .and_then(Value::as_u64)
            .is_some(),
        "blocker count required"
    );
    ensure!(
        object
            .get("transition")
            .and_then(Value::as_str)
            .is_some_and(|s| !s.trim().is_empty()),
        "transition required"
    );
    Ok(value)
}

pub(super) fn compare(expected: &Value, actual: &Value, run: RunId) -> (Value, Value, Vec<String>) {
    let mut errors = Vec::new();
    let expected = normalize(expected, run).unwrap_or_else(|_| {
        errors.push("invalid_expected_projection".into());
        expected.clone()
    });
    let actual = normalize(actual, run).unwrap_or_else(|_| {
        errors.push("invalid_projected_projection".into());
        actual.clone()
    });
    for field in [
        "review_obligation_schema_version",
        "obligations",
        "sources",
        "avg_score",
        "min_score",
        "blocker_count",
        "transition",
    ] {
        if expected.get(field) != actual.get(field) {
            errors.push(field.into());
        }
    }
    (expected, actual, errors)
}

pub(super) async fn verify_sources(
    conn: &mut SqliteConnection,
    value: &Value,
    run: RunId,
) -> Result<()> {
    let mut pending = vec![value];
    while let Some(value) = pending.pop() {
        match value {
            Value::Object(object) => {
                if ["run_id", "name", "producing_generation", "source_sha256"]
                    .iter()
                    .all(|key| object.contains_key(*key))
                {
                    let source: SourceReference = serde_json::from_value(value.clone())?;
                    ensure!(source.run_id == run, "cross-run shadow source");
                    verify_source_tx(conn, &source).await?;
                } else {
                    pending.extend(object.values());
                }
            }
            Value::Array(values) => pending.extend(values),
            _ => {}
        }
    }
    Ok(())
}
