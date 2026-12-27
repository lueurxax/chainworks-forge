//! Explicit historical fixture data expansion; never calls a live producer.
use super::{finish_json, Result, SOURCE_DIRECTORY};
use serde_yaml::{Mapping, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeSet,
    fs,
    path::{Component, Path, PathBuf},
};

const SOURCE: &str = "operator-readback-templates.json";
const PINS: &str = "operator-readback.sha256.json";
const LAYOUT: &str = "operator-readback-layout.json";

fn load(root: &Path, name: &str) -> Result<Value> {
    Ok(serde_yaml::from_slice(&fs::read(
        root.join(SOURCE_DIRECTORY).join(name),
    )?)?)
}

fn object(value: &Value) -> Result<&Mapping> {
    value
        .as_mapping()
        .ok_or_else(|| "fixture mapping required".into())
}

fn string(value: &Value) -> Result<&str> {
    value
        .as_str()
        .ok_or_else(|| "fixture string required".into())
}

fn resolve(name: &str, definitions: &Mapping, stack: &mut Vec<String>) -> Result<Value> {
    if stack.iter().any(|entry| entry == name) {
        return Err(format!("fixture template cycle: {name}").into());
    }
    let source = definitions
        .get(Value::String(name.into()))
        .ok_or("unknown fixture template")?;
    stack.push(name.into());
    let result = expand(source, definitions, stack);
    stack.pop();
    result
}

fn merge(base: &Value, patch: &Value) -> Result<Value> {
    if let Some(fields) = patch.as_mapping() {
        if fields.len() == 1 {
            if let Some(replacement) = fields.get(Value::String("$replace".into())) {
                return Ok(replacement.clone());
            }
        }
        if let Some(original) = base.as_mapping() {
            let mut merged = original.clone();
            for (key, value) in fields {
                let value = match original.get(key) {
                    Some(prior) => merge(prior, value)?,
                    None => merge(&Value::Null, value)?,
                };
                merged.insert(key.clone(), value);
            }
            return Ok(Value::Mapping(merged));
        }
    }
    Ok(patch.clone())
}

pub(super) fn expand(
    value: &Value,
    definitions: &Mapping,
    stack: &mut Vec<String>,
) -> Result<Value> {
    match value {
        Value::Mapping(fields) => {
            if let Some(name) = fields.get(Value::String("$use".into())) {
                let base = resolve(string(name)?, definitions, stack)?;
                let mut patch = fields.clone();
                patch.shift_remove(Value::String("$use".into()));
                return if patch.is_empty() {
                    Ok(base)
                } else {
                    merge(&base, &expand(&Value::Mapping(patch), definitions, stack)?)
                };
            }
            let mut result = Mapping::new();
            for (key, value) in fields {
                if let Some(name) = string(key)?.strip_prefix("$include:") {
                    let base = resolve(name, definitions, stack)?;
                    let included = merge(&base, &expand(value, definitions, stack)?)?;
                    for (key, value) in object(&included)? {
                        if result.insert(key.clone(), value.clone()).is_some() {
                            return Err("duplicate expanded fixture field".into());
                        }
                    }
                } else if result
                    .insert(key.clone(), expand(value, definitions, stack)?)
                    .is_some()
                {
                    return Err("duplicate expanded fixture field".into());
                }
            }
            Ok(Value::Mapping(result))
        }
        Value::Sequence(items) => Ok(Value::Sequence(
            items
                .iter()
                .map(|item| expand(item, definitions, stack))
                .collect::<Result<_>>()?,
        )),
        _ => Ok(value.clone()),
    }
}

fn inline_json(value: &Value) -> Result<String> {
    Ok(match value {
        Value::Mapping(fields) => format!(
            "{{{}}}",
            fields
                .iter()
                .map(|(key, value)| {
                    Ok(format!(
                        "{}: {}",
                        serde_json::to_string(string(key)?)?,
                        inline_json(value)?
                    ))
                })
                .collect::<Result<Vec<_>>>()?
                .join(", ")
        ),
        Value::Sequence(items) => format!(
            "[{}]",
            items
                .iter()
                .map(inline_json)
                .collect::<Result<Vec<_>>>()?
                .join(", ")
        ),
        _ => serde_json::to_string(value)?,
    })
}

fn render(value: &Value, inline: &[Value], pointer: &str, depth: usize) -> Result<String> {
    let compact = inline.iter().any(|path| path.as_str() == Some(pointer));
    if compact {
        return inline_json(value);
    }
    if !matches!(value, Value::Mapping(_) | Value::Sequence(_)) {
        return Ok(serde_json::to_string(value)?);
    }
    let indentation = "  ".repeat(depth + 1);
    let (open, close, rows) = match value {
        Value::Mapping(fields) if !fields.is_empty() => {
            let rows = fields
                .iter()
                .map(|(key, item)| {
                    let key = string(key)?;
                    let child = format!("{pointer}/{}", key.replace('~', "~0").replace('/', "~1"));
                    Ok(format!(
                        "{indentation}{}: {}",
                        serde_json::to_string(key)?,
                        render(item, inline, &child, depth + 1)?
                    ))
                })
                .collect::<Result<Vec<_>>>()?;
            ('{', '}', rows)
        }
        Value::Sequence(items) if !items.is_empty() => {
            let rows = items
                .iter()
                .enumerate()
                .map(|(index, item)| {
                    Ok(format!(
                        "{indentation}{}",
                        render(item, inline, &format!("{pointer}/{index}"), depth + 1)?
                    ))
                })
                .collect::<Result<Vec<_>>>()?;
            ('[', ']', rows)
        }
        _ => return Ok(serde_json::to_string(value)?),
    };
    Ok(format!(
        "{open}\n{}\n{}{close}",
        rows.join(",\n"),
        "  ".repeat(depth)
    ))
}

pub(super) fn watched_paths(root: &Path) -> Vec<PathBuf> {
    let mut paths = [SOURCE, PINS, LAYOUT]
        .map(|name| root.join(SOURCE_DIRECTORY).join(name))
        .to_vec();
    if let Ok(source) = load(root, SOURCE) {
        if let Some(fixtures) = source["fixtures"].as_mapping() {
            paths.extend(
                fixtures
                    .keys()
                    .filter_map(Value::as_str)
                    .map(|name| root.join(name)),
            );
        }
    }
    paths
}

pub(super) fn rendered(root: &Path) -> Result<Vec<(PathBuf, Vec<u8>)>> {
    let source = load(root, SOURCE)?;
    if source["schema_version"] != "operator_readback_frozen_templates_v1" {
        return Err("unsupported frozen fixture schema".into());
    }
    let pins = load(root, PINS)?;
    let layouts = load(root, LAYOUT)?;
    let fixtures = object(&source["fixtures"])?;
    let pins = object(&pins)?;
    let layouts = object(&layouts)?;
    let inventory = fixtures
        .keys()
        .map(string)
        .collect::<Result<BTreeSet<_>>>()?;
    if inventory != pins.keys().map(string).collect::<Result<_>>()?
        || !layouts
            .keys()
            .all(|key| key.as_str().is_some_and(|key| inventory.contains(key)))
    {
        return Err("frozen fixture inventory mismatch".into());
    }
    let definitions = object(&source["templates"])?;
    fixtures
        .iter()
        .map(|(name, node)| {
            let name_text = string(name)?;
            let path = Path::new(name_text);
            if !name_text.starts_with("control-plane/contracts/rollout/")
                || name_text
                    .split('/')
                    .any(|part| part.is_empty() || part == ".")
                || path.components().any(|part| {
                    matches!(
                        part,
                        Component::ParentDir | Component::RootDir | Component::Prefix(_)
                    )
                })
            {
                return Err("unsafe frozen fixture output path".into());
            }
            let profile = layouts
                .get(name)
                .cloned()
                .unwrap_or(Value::Mapping(Mapping::new()));
            let inline = profile["inline"]
                .as_sequence()
                .map(Vec::as_slice)
                .unwrap_or(&[]);
            let expanded = expand(node, definitions, &mut Vec::new())?;
            let json = render(&expanded, inline, "", 0)?;
            let bytes = finish_json(
                json,
                profile["ascii"].as_bool().unwrap_or(false),
                profile["newline"].as_bool().unwrap_or(true),
            );
            if format!("{:x}", Sha256::digest(&bytes)) != string(pins.get(name).unwrap())? {
                return Err(format!("frozen fixture checksum mismatch: {name_text}").into());
            }
            Ok((root.join(path), bytes))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inline_containers_preserve_spaced_separators_and_escaped_strings() {
        let value: Value = serde_yaml::from_str(
            r#"{"text":"a,b: c \"quoted\"\n雪😀","items":[1,{"next":"x,y:z"}]}"#,
        )
        .unwrap();
        let json = render(&value, &[Value::String(String::new())], "", 0).unwrap();
        let expected = r#"{"text": "a,b: c \"quoted\"\n雪😀", "items": [1, {"next": "x,y:z"}]}"#;
        assert_eq!(json, expected);
        assert_eq!(finish_json(json.clone(), false, false), expected.as_bytes());
        assert_eq!(finish_json(json, true, true), concat!(
            r#"{"text": "a,b: c \"quoted\"\n\u96ea\ud83d\ude00", "items": [1, {"next": "x,y:z"}]}"#,
            "\n").as_bytes());
    }

    #[test]
    fn use_and_include_append_fields_in_source_order_and_override_in_place() {
        let definitions: Mapping =
            serde_yaml::from_str(r#"{"base":{"a":1,"keep":2},"group":{"included":3}}"#).unwrap();
        let node: Value =
            serde_yaml::from_str(r#"{"$use":"base","b":4,"$include:group":{},"a":9,"c":5}"#)
                .unwrap();
        let value = expand(&node, &definitions, &mut Vec::new()).unwrap();
        assert_eq!(
            serde_json::to_string(&value).unwrap(),
            r#"{"a":9,"keep":2,"b":4,"included":3,"c":5}"#
        );
    }

    #[test]
    fn replace_removes_old_fields_and_unwraps_new_keys_while_lists_replace_whole() {
        let base: Value =
            serde_yaml::from_str(r#"{"object":{"remove":1,"keep":2},"list":[1,2]}"#).unwrap();
        let patch: Value = serde_yaml::from_str(
            r#"{"object":{"$replace":{"only":3}},"list":[9],"new":{"$replace":{"value":4}}}"#,
        )
        .unwrap();
        assert_eq!(
            serde_json::to_string(&merge(&base, &patch).unwrap()).unwrap(),
            r#"{"object":{"only":3},"list":[9],"new":{"value":4}}"#
        );
    }
}
