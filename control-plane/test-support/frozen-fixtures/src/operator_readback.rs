//! Explicit historical fixture data expansion; never calls a live producer.
use super::Result;
use serde_yaml::{Mapping, Value};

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

#[cfg(test)]
mod tests {
    use super::*;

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
