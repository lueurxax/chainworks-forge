//! Bounded JSON Patch and exact Markdown amendments. Authority is resolved from
//! logical item identity before every operation, never from a cached array index.
use super::{
    drafts::{
        AmendmentGrant, AmendmentScope, DraftOperation, LogicalItem, ScopedJsonField,
        NATIVE_SEMANTIC_DEFECT_PREFIX,
    },
    OutputError,
};
use anyhow::Result;
use serde_json::Value;
use std::collections::BTreeMap;

fn invalid<T>() -> Result<T> {
    Err(OutputError::InvalidRequest.into())
}
fn denied<T>() -> Result<T> {
    Err(OutputError::Scope.into())
}

pub(super) fn pointer(path: &str) -> Result<Vec<String>> {
    if path.is_empty() {
        return Ok(vec![]);
    }
    let Some(tail) = path.strip_prefix('/') else {
        return invalid();
    };
    tail.split('/')
        .map(|part| {
            let mut token = String::new();
            let mut chars = part.chars();
            while let Some(c) = chars.next() {
                if c == '~' {
                    match chars.next() {
                        Some('0') => token.push('~'),
                        Some('1') => token.push('/'),
                        _ => return invalid(),
                    }
                } else {
                    token.push(c);
                }
            }
            Ok(token)
        })
        .collect()
}
fn index(token: &str, len: usize, append: bool) -> Result<usize> {
    if append && token == "-" {
        return Ok(len);
    }
    if token.is_empty()
        || (token.len() > 1 && token.starts_with('0'))
        || !token.bytes().all(|c| c.is_ascii_digit())
    {
        return invalid();
    }
    let n: usize = token.parse().map_err(|_| OutputError::InvalidRequest)?;
    if n > len || (!append && n == len) {
        return invalid();
    }
    Ok(n)
}
fn at<'a>(mut value: &'a Value, path: &[String]) -> Result<&'a Value> {
    for key in path {
        value = match value {
            Value::Object(map) => map.get(key).ok_or(OutputError::InvalidRequest)?,
            Value::Array(items) => &items[index(key, items.len(), false)?],
            _ => return invalid(),
        };
    }
    Ok(value)
}
fn at_mut<'a>(mut value: &'a mut Value, path: &[String]) -> Result<&'a mut Value> {
    for key in path {
        value = match value {
            Value::Object(map) => map.get_mut(key).ok_or(OutputError::InvalidRequest)?,
            Value::Array(items) => {
                let n = index(key, items.len(), false)?;
                &mut items[n]
            }
            _ => return invalid(),
        };
    }
    Ok(value)
}
fn logical_prefix(doc: &Value, item: &LogicalItem) -> Result<Vec<String>> {
    if item.id_field.is_empty() || item.item_id.is_empty() {
        return invalid();
    }
    let mut prefix = pointer(&item.array_pointer)?;
    let items = at(doc, &prefix)?
        .as_array()
        .ok_or(OutputError::InvalidRequest)?;
    let matches: Vec<usize> = items
        .iter()
        .enumerate()
        .filter_map(|(i, v)| {
            (v.get(&item.id_field).and_then(Value::as_str) == Some(item.item_id.as_str()))
                .then_some(i)
        })
        .collect();
    if matches.len() != 1 {
        return denied();
    }
    prefix.push(matches[0].to_string());
    Ok(prefix)
}
fn allowed(doc: &Value, paths: &[String], item: Option<&LogicalItem>) -> Result<Vec<Vec<String>>> {
    let prefix = match item {
        Some(i) => logical_prefix(doc, i)?,
        None => vec![],
    };
    paths
        .iter()
        .map(|path| {
            let tail = pointer(path)?;
            if tail.is_empty() {
                return denied();
            }
            if item.is_some_and(|i| tail.first() == Some(&i.id_field)) {
                return denied();
            }
            let mut p = prefix.clone();
            p.extend(tail);
            Ok(p)
        })
        .collect()
}

impl ScopedJsonField {
    pub fn operation(&self) -> &str {
        match self {
            Self::Pointer { operation, .. } => operation,
            Self::ItemField { .. } | Self::PinnedText { .. } => "replace",
        }
    }

    fn tokens(&self, doc: &Value) -> Result<Vec<String>> {
        match self {
            Self::Pointer { path, .. } => {
                let path = pointer(path)?;
                if path.is_empty() {
                    return denied();
                }
                Ok(path)
            }
            Self::ItemField { item, field } => {
                let mut path = logical_prefix(doc, item)?;
                if field.is_empty() || field == &item.id_field {
                    return denied();
                }
                path.push(field.clone());
                at(doc, &path)?;
                Ok(path)
            }
            Self::PinnedText {
                item,
                text_field,
                known_text_hashes,
            } => {
                if text_field.is_empty()
                    || text_field == &item.id_field
                    || known_text_hashes.is_empty()
                    || known_text_hashes.len() > 8
                {
                    return denied();
                }
                let mut path = pointer(&item.array_pointer)?;
                let rows = at(doc, &path)?
                    .as_array()
                    .ok_or(OutputError::InvalidRequest)?;
                let mut matches = rows.iter().enumerate().filter(|(_, row)| {
                    row.as_str().is_some_and(|text| {
                        known_text_hashes
                            .contains(&crate::evidence_spool::sha256_hex(text.as_bytes()))
                    }) || row.get(&item.id_field).and_then(Value::as_str)
                        == Some(item.item_id.as_str())
                });
                let (index, row) = matches.next().ok_or(OutputError::Scope)?;
                if matches.next().is_some()
                    || (row.is_object()
                        && (!row.as_object().is_some_and(|map| map.len() == 2)
                            || row.get(text_field).and_then(Value::as_str).is_none()))
                {
                    return denied();
                }
                path.push(index.to_string());
                Ok(path)
            }
        }
    }

    /// Resolve the exact RFC 6901 address against these immutable parent bytes.
    /// Stored grants independently re-resolve the same selector when applying a patch.
    pub fn resolve_pointer(&self, doc: &Value) -> Result<String> {
        Ok(self
            .tokens(doc)?
            .iter()
            .fold(String::new(), |mut path, token| {
                path.push('/');
                path.push_str(&token.replace('~', "~0").replace('/', "~1"));
                path
            }))
    }
}

fn resolve_fields(doc: &Value, fields: &[ScopedJsonField]) -> Result<Vec<Vec<String>>> {
    if fields.is_empty() || fields.len() > 64 {
        return invalid();
    }
    let mut resolved = Vec::<Vec<String>>::new();
    for field in fields {
        if !matches!(field.operation(), "replace" | "remove") {
            return invalid();
        }
        let tokens = field.tokens(doc)?;
        if resolved
            .iter()
            .any(|other| other.starts_with(&tokens) || tokens.starts_with(other))
        {
            return denied();
        }
        resolved.push(tokens);
    }
    Ok(resolved)
}

fn apply_fields(
    content: &str,
    output: &str,
    fields: &[ScopedJsonField],
    operations: &[DraftOperation],
) -> Result<String> {
    let original: Value = serde_json::from_str(content).map_err(|_| OutputError::InvalidRequest)?;
    let mut document = original.clone();
    let resolved = resolve_fields(&document, fields)?;
    for operation in operations {
        let DraftOperation::Json {
            output_name,
            op,
            path,
            value,
        } = operation
        else {
            return denied();
        };
        let path = pointer(path)?;
        if output_name != output
            || !resolved
                .iter()
                .zip(fields)
                .any(|(target, field)| target == &path && field.operation() == op)
        {
            return denied();
        }
        if op == "remove" && value.is_some() {
            return invalid();
        }
        patch(&mut document, op, &path, value)?;
        if resolve_fields(&document, fields)? != resolved {
            return denied();
        }
    }
    if !diff_allowed(&original, &document, &mut vec![], &resolved) {
        return denied();
    }
    Ok(serde_json::to_string(&document)?)
}
fn permitted(path: &[String], allowed: &[Vec<String>]) -> bool {
    allowed.iter().any(|a| path.starts_with(a))
}

/// Recheck actual content changes in addition to the submitted operation paths.
fn diff_allowed(
    before: &Value,
    after: &Value,
    path: &mut Vec<String>,
    allowed: &[Vec<String>],
) -> bool {
    if before == after || permitted(path, allowed) {
        return true;
    }
    match (before, after) {
        (Value::Object(a), Value::Object(b)) => {
            let keys: std::collections::BTreeSet<&String> = a.keys().chain(b.keys()).collect();
            keys.into_iter().all(|key| {
                path.push(key.clone());
                let ok = match (a.get(key), b.get(key)) {
                    (Some(x), Some(y)) => diff_allowed(x, y, path, allowed),
                    _ => permitted(path, allowed),
                };
                path.pop();
                ok
            })
        }
        (Value::Array(a), Value::Array(b)) if a.len() == b.len() => {
            a.iter().zip(b).enumerate().all(|(i, (x, y))| {
                path.push(i.to_string());
                let ok = diff_allowed(x, y, path, allowed);
                path.pop();
                ok
            })
        }
        _ => false,
    }
}
// RFC 6902 test compares JSON numbers by numeric value, including within
// arrays/objects. Integer-to-float equality must not round large integers.
fn json_equal(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(a), Value::Number(b)) => {
            let integer = |n: &serde_json::Number| {
                n.as_i64()
                    .map(i128::from)
                    .or_else(|| n.as_u64().map(i128::from))
            };
            match (integer(a), integer(b)) {
                (Some(a), Some(b)) => a == b,
                (Some(i), None) | (None, Some(i)) => {
                    let f = if integer(a).is_none() {
                        a.as_f64()
                    } else {
                        b.as_f64()
                    };
                    f.is_some_and(|f| {
                        f.fract() == 0.0
                            && f >= i64::MIN as f64
                            && f < (u64::MAX as f64)
                            && f as i128 == i
                    })
                }
                (None, None) => a.as_f64() == b.as_f64(),
            }
        }
        (Value::Array(a), Value::Array(b)) => {
            a.len() == b.len() && a.iter().zip(b).all(|(a, b)| json_equal(a, b))
        }
        (Value::Object(a), Value::Object(b)) => {
            a.len() == b.len()
                && a.iter()
                    .all(|(key, a)| b.get(key).is_some_and(|b| json_equal(a, b)))
        }
        _ => a == b,
    }
}

/// serde_json refuses to read a document nested deeper than this.
const MAX_NESTING: usize = 127;

fn nesting(value: &Value) -> usize {
    match value {
        Value::Array(items) => 1 + items.iter().map(nesting).max().unwrap_or(0),
        Value::Object(map) => 1 + map.values().map(nesting).max().unwrap_or(0),
        _ => 0,
    }
}

fn patch(doc: &mut Value, op: &str, path: &[String], value: &Option<Value>) -> Result<()> {
    if op == "test" {
        if !value
            .as_ref()
            .is_some_and(|expected| at(doc, path).is_ok_and(|actual| json_equal(actual, expected)))
        {
            return invalid();
        }
        return Ok(());
    }
    // Each value was parsed alone. Without this bound, operations could extend
    // one another into a document that no reader can parse or safely recurse.
    if path.len() + value.as_ref().map_or(0, nesting) > MAX_NESTING {
        return invalid();
    }
    let (key, parent) = path.split_last().ok_or(OutputError::Scope)?;
    let target = at_mut(doc, parent)?;
    match target {
        Value::Object(map) => match op {
            "add" => {
                map.insert(
                    key.clone(),
                    value.clone().ok_or(OutputError::InvalidRequest)?,
                );
            }
            "replace" => {
                if !map.contains_key(key) {
                    return invalid();
                }
                map.insert(
                    key.clone(),
                    value.clone().ok_or(OutputError::InvalidRequest)?,
                );
            }
            "remove" => {
                if map.remove(key).is_none() {
                    return invalid();
                }
            }
            _ => return invalid(),
        },
        Value::Array(items) => {
            let n = index(key, items.len(), op == "add")?;
            match op {
                "add" => items.insert(n, value.clone().ok_or(OutputError::InvalidRequest)?),
                "replace" => items[n] = value.clone().ok_or(OutputError::InvalidRequest)?,
                "remove" => {
                    items.remove(n);
                }
                _ => return invalid(),
            }
        }
        _ => return invalid(),
    }
    Ok(())
}
fn unique_range(text: &str, old: &str) -> Result<usize> {
    if old.is_empty() {
        return invalid();
    }
    let mut matches = text
        .char_indices()
        .filter_map(|(n, _)| text[n..].starts_with(old).then_some(n));
    let first = matches.next().ok_or(OutputError::InvalidRequest)?;
    if matches.next().is_some() {
        return invalid();
    }
    Ok(first)
}

pub(super) fn validate_scope(scope: &AmendmentScope, content: &str) -> Result<Option<String>> {
    match scope {
        AmendmentScope::Bundle { .. } => invalid(),
        AmendmentScope::JsonFields { fields } => {
            let doc: Value =
                serde_json::from_str(content).map_err(|_| OutputError::InvalidRequest)?;
            resolve_fields(&doc, fields)?;
            Ok(None)
        }
        AmendmentScope::Json {
            allowed_paths,
            allowed_operations,
            logical_item,
        } => {
            if allowed_paths.is_empty()
                || allowed_paths.len() > 64
                || allowed_operations.is_empty()
                || allowed_operations
                    .iter()
                    .any(|s| !matches!(s.as_str(), "test" | "add" | "replace" | "remove"))
            {
                return invalid();
            }
            let doc: Value =
                serde_json::from_str(content).map_err(|_| OutputError::InvalidRequest)?;
            allowed(&doc, allowed_paths, logical_item.as_ref())?;
            Ok(None)
        }
        AmendmentScope::Markdown { old_text } => {
            unique_range(content, old_text)?;
            Ok(Some(crate::evidence_spool::sha256_hex(old_text.as_bytes())))
        }
    }
}

pub(super) fn validate_grant_scope(
    scope: &AmendmentScope,
    outputs: &BTreeMap<String, String>,
    anchor: &str,
) -> Result<Option<String>> {
    if let AmendmentScope::Bundle { outputs: scopes } = scope {
        if scopes.is_empty() || scopes.len() > 3 || !scopes.contains_key(anchor) {
            return invalid();
        }
        for (name, scope) in scopes {
            if !matches!(
                name.as_str(),
                "proposal_current" | "proposal_revision_summary" | "proposal_feedback_coverage"
            ) || !matches!(
                scope,
                AmendmentScope::Json { .. } | AmendmentScope::JsonFields { .. }
            ) {
                return denied();
            }
            validate_scope(scope, outputs.get(name).ok_or(OutputError::Undeclared)?)?;
        }
        Ok(None)
    } else {
        validate_scope(scope, outputs.get(anchor).ok_or(OutputError::Undeclared)?)
    }
}

/// Compute candidate bytes using the exact settlement patch rules. This pure
/// operation does not issue a grant, prove claims, or persist an amendment.
pub fn apply(
    outputs: &BTreeMap<String, String>,
    grant: &AmendmentGrant,
    operations: &[DraftOperation],
) -> Result<BTreeMap<String, String>> {
    if operations.is_empty() || operations.len() > 128 {
        return invalid();
    }
    if let AmendmentScope::Bundle { outputs: scopes } = &grant.request.scope {
        // Previously accepted receipts replay before applying. Unsettled native
        // grants from older binaries require fresh logical field authority.
        if grant
            .request
            .defect_id
            .starts_with(NATIVE_SEMANTIC_DEFECT_PREFIX)
            && (scopes.len() != 3
                || !scopes
                    .values()
                    .all(|scope| matches!(scope, AmendmentScope::JsonFields { .. })))
        {
            return denied();
        }
        validate_grant_scope(&grant.request.scope, outputs, &grant.request.output_name)?;
        let mut grouped: BTreeMap<String, Vec<DraftOperation>> = BTreeMap::new();
        for operation in operations {
            let DraftOperation::Json { output_name, .. } = operation else {
                return denied();
            };
            if !scopes.contains_key(output_name) {
                return denied();
            }
            grouped
                .entry(output_name.clone())
                .or_default()
                .push(operation.clone());
        }
        let mut candidate = outputs.clone();
        for (name, operations) in grouped {
            let mut scoped = grant.clone();
            scoped.request.output_name = name.clone();
            scoped.request.scope = scopes[&name].clone();
            scoped.markdown_old_sha256 = None;
            candidate = apply(&candidate, &scoped, &operations)?;
        }
        return Ok(candidate);
    }
    let output = &grant.request.output_name;
    let content = outputs.get(output).ok_or(OutputError::Undeclared)?;
    let next = match &grant.request.scope {
        AmendmentScope::Bundle { .. } => return invalid(),
        AmendmentScope::JsonFields { fields } => apply_fields(content, output, fields, operations)?,
        AmendmentScope::Json {
            allowed_paths,
            allowed_operations,
            logical_item,
        } => {
            let original: Value =
                serde_json::from_str(content).map_err(|_| OutputError::InvalidRequest)?;
            let mut doc = original.clone();
            for operation in operations {
                let DraftOperation::Json {
                    output_name,
                    op,
                    path,
                    value,
                } = operation
                else {
                    return denied();
                };
                if output_name != output || !allowed_operations.contains(op) {
                    return denied();
                }
                if op == "remove" && value.is_some() {
                    return invalid();
                }
                let scope = allowed(&doc, allowed_paths, logical_item.as_ref())?;
                let path = pointer(path)?;
                if !permitted(&path, &scope) {
                    return denied();
                }
                let previous = doc.clone();
                patch(&mut doc, op, &path, value)?;
                // Resolve again after mutation: deleting/renaming the item never expands a grant.
                let after = allowed(&doc, allowed_paths, logical_item.as_ref())?;
                if after != scope || !diff_allowed(&previous, &doc, &mut vec![], &scope) {
                    return denied();
                }
            }
            let scope = allowed(&original, allowed_paths, logical_item.as_ref())?;
            if !diff_allowed(&original, &doc, &mut vec![], &scope) {
                return denied();
            }
            serde_json::to_string(&doc)?
        }
        AmendmentScope::Markdown { old_text } => {
            if operations.len() != 1 {
                return denied();
            }
            let DraftOperation::Markdown {
                output_name,
                old_text: old,
                new_text,
            } = &operations[0]
            else {
                return denied();
            };
            if output_name != output
                || old != old_text
                || grant.markdown_old_sha256.as_deref()
                    != Some(crate::evidence_spool::sha256_hex(old.as_bytes()).as_str())
            {
                return denied();
            }
            let start = unique_range(content, old)?;
            let mut next = content.clone();
            next.replace_range(start..start + old.len(), new_text);
            next
        }
    };
    let mut result = outputs.clone();
    result.insert(output.clone(), next);
    Ok(result)
}

#[cfg(test)]
mod p114_bundle_tests {
    use super::*;
    use crate::repos::workflow_outputs::drafts::{DraftBasis, IssueGrant};
    use serde_json::json;

    fn grant(scope: AmendmentScope) -> AmendmentGrant {
        AmendmentGrant {
            grant_id: "semantic-grant".into(),
            request: IssueGrant {
                basis: DraftBasis {
                    run_id: domain::ids::RunId::new(),
                    source_stage_execution_id: "stage".into(),
                    source_agent_execution_id: "source".into(),
                    task_name: "refine_proposal".into(),
                    review_pass_id: "pass".into(),
                    input_generation: 1,
                    input_hashes: BTreeMap::new(),
                },
                current_stage_execution_id: "stage".into(),
                current_agent_execution_id: "current".into(),
                parent_revision_id: "root".into(),
                defect_id: "semantic-defect".into(),
                output_name: "proposal_current".into(),
                scope,
                max_amendments: 2,
            },
            parent_hashes: BTreeMap::new(),
            markdown_old_sha256: None,
        }
    }

    #[test]
    fn amended_json_cannot_nest_beyond_what_its_readers_parse() {
        let nested = |levels: usize| (0..levels).fold(json!(0), |leaf, _| json!({ "a": leaf }));
        let outputs = BTreeMap::from([(
            "proposal_current".to_owned(),
            json!({"notes": 0, "unrelated": "keep"}).to_string(),
        )]);
        let grant = grant(AmendmentScope::Json {
            allowed_paths: vec!["/notes".into()],
            allowed_operations: vec!["replace".into()],
            logical_item: None,
        });
        let replace = |depth: usize, levels: usize| DraftOperation::Json {
            output_name: "proposal_current".into(),
            op: "replace".into(),
            path: format!("/notes{}", "/a".repeat(depth)),
            value: Some(nested(levels)),
        };
        // The document itself is one level; serde_json reads 127 of them.
        let deepest = apply(&outputs, &grant, &[replace(0, 100), replace(100, 26)]).unwrap();
        serde_json::from_str::<Value>(&deepest["proposal_current"]).unwrap();
        // Every value parses on its own; only the assembled document does not.
        for operations in [
            vec![replace(0, 100), replace(100, 27)],
            (0..128).map(|n| replace(n * 120, 120)).collect(),
        ] {
            let error = apply(&outputs, &grant, &operations).unwrap_err();
            assert!(matches!(
                error.downcast_ref::<OutputError>(),
                Some(OutputError::InvalidRequest)
            ));
        }
    }

    #[test]
    fn coherent_three_output_patch_is_atomic_and_rejects_an_ungranted_last_operation() {
        let outputs: BTreeMap<String, String> = BTreeMap::from([
            (
                "proposal_current".into(),
                json!({"claim":"old","unrelated":"keep"}).to_string(),
            ),
            (
                "proposal_revision_summary".into(),
                json!({"claim":"old","unrelated":"keep"}).to_string(),
            ),
            (
                "proposal_feedback_coverage".into(),
                json!({"claim":"old","unrelated":"keep"}).to_string(),
            ),
        ]);
        let scopes = outputs
            .keys()
            .map(|name| {
                (
                    name.clone(),
                    AmendmentScope::Json {
                        allowed_paths: vec!["/claim".into()],
                        allowed_operations: vec!["replace".into()],
                        logical_item: None,
                    },
                )
            })
            .collect();
        let grant = grant(AmendmentScope::Bundle { outputs: scopes });
        let mut operations: Vec<_> = outputs
            .keys()
            .map(|name| DraftOperation::Json {
                output_name: name.clone(),
                op: "replace".into(),
                path: "/claim".into(),
                value: Some(json!("corrected")),
            })
            .collect();
        assert_eq!(
            validate_grant_scope(&grant.request.scope, &outputs, "proposal_current").unwrap(),
            None
        );
        let candidate = apply(&outputs, &grant, &operations).unwrap();
        for (name, value) in &candidate {
            let value: Value = serde_json::from_str(value).unwrap();
            assert_eq!(value["claim"], "corrected", "{name}");
            assert_eq!(value["unrelated"], "keep", "{name}");
        }
        operations.push(DraftOperation::Json {
            output_name: "proposal_feedback_coverage".into(),
            op: "replace".into(),
            path: "/unrelated".into(),
            value: Some(json!("escape")),
        });
        assert!(apply(&outputs, &grant, &operations).is_err());
        assert!(outputs
            .values()
            .all(|value| serde_json::from_str::<Value>(value).unwrap()["claim"] == "old"));
    }
}
