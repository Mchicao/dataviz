use crate::safety::scan_properties;
use crate::value::{Object, check_keys, ordered, py_str, string};
use serde_json::{Map, Value};

pub fn object<'a>(raw: &'a Value, label: &str) -> Result<&'a Object, String> {
    raw.as_object()
        .ok_or_else(|| format!("{label} must be an object"))
}

pub fn keyed_object<'a>(
    raw: &'a Value,
    allowed: &[&str],
    label: &str,
) -> Result<&'a Object, String> {
    let object = object(raw, label)?;
    check_keys(object, allowed, label)?;
    Ok(object)
}

pub fn identifier(object: &Object, key: &str, label: &str) -> Result<Value, String> {
    match object.get(key) {
        Some(Value::String(text)) if !text.is_empty() => Ok(string(text.clone())),
        _ => Err(format!("{label} {key} must be a non-empty string")),
    }
}

pub fn text_or(object: &Object, key: &str, default: &str, label: &str) -> Result<Value, String> {
    match object.get(key) {
        None => Ok(string(default)),
        Some(Value::String(text)) => Ok(string(text.clone())),
        Some(_) => Err(format!("{label} {key} must be a string")),
    }
}

pub fn flag_or(object: &Object, key: &str, default: bool, label: &str) -> Result<Value, String> {
    match object.get(key) {
        None => Ok(Value::Bool(default)),
        Some(Value::Bool(flag)) => Ok(Value::Bool(*flag)),
        Some(_) => Err(format!("{label} {key} must be a boolean")),
    }
}

pub fn number_or(object: &Object, key: &str, default: Value, label: &str) -> Result<Value, String> {
    match object.get(key) {
        None => Ok(default),
        Some(value @ Value::Number(_)) => Ok(value.clone()),
        Some(_) => Err(format!("{label} {key} must be a number")),
    }
}

pub fn numeric(value: &Value) -> f64 {
    value
        .as_number()
        .and_then(|number| number.as_str().parse::<f64>().ok())
        .unwrap_or(f64::NAN)
}

pub fn any_or_null(object: &Object, key: &str) -> Value {
    object.get(key).cloned().unwrap_or(Value::Null)
}

pub fn enum_or(
    object: &Object,
    key: &str,
    allowed: &[&str],
    default: Option<&str>,
    label: &str,
) -> Result<Value, String> {
    match (object.get(key), default) {
        (None, Some(default)) => Ok(string(default)),
        (Some(Value::String(text)), _) if allowed.contains(&text.as_str()) => {
            Ok(string(text.clone()))
        }
        (Some(Value::String(text)), _) => {
            Err(format!("{label} {key} {} is not allowed", py_str(text)))
        }
        _ => Err(format!("{label} {key} is required")),
    }
}

pub fn string_items(object: &Object, key: &str, label: &str) -> Result<Value, String> {
    match object.get(key) {
        None => Ok(Value::Array(Vec::new())),
        Some(Value::Array(items)) if items.iter().all(Value::is_string) => {
            Ok(Value::Array(items.clone()))
        }
        Some(_) => Err(format!("{label} {key} must be a list of strings")),
    }
}

pub fn scalar_items(object: &Object, key: &str, label: &str) -> Result<Value, String> {
    match object.get(key) {
        None => Ok(Value::Array(Vec::new())),
        Some(Value::Array(items))
            if items
                .iter()
                .all(|item| !item.is_array() && !item.is_object()) =>
        {
            Ok(Value::Array(items.clone()))
        }
        Some(_) => Err(format!("{label} {key} must contain scalars")),
    }
}

pub fn items<'a>(object: &'a Object, key: &str, label: &str) -> Result<&'a [Value], String> {
    match object.get(key) {
        None => Ok(&[]),
        Some(Value::Array(items)) => Ok(items),
        Some(_) => Err(format!("{label} {key} must be a list")),
    }
}

pub fn parsed_items(
    object: &Object,
    key: &str,
    label: &str,
    parse: fn(&Value) -> Result<Value, String>,
) -> Result<Value, String> {
    items(object, key, label)?
        .iter()
        .map(parse)
        .collect::<Result<Vec<_>, _>>()
        .map(Value::Array)
}

pub fn safe_properties(object: &Object, key: &str, context: &str) -> Result<Value, String> {
    match object.get(key) {
        None => Ok(Value::Object(Map::new())),
        Some(properties) => {
            scan_properties(properties, context)?;
            Ok(properties.clone())
        }
    }
}

pub fn nested_or(
    object: &Object,
    key: &str,
    label: &str,
    parse: fn(Option<&Object>) -> Result<Value, String>,
) -> Result<Value, String> {
    match object.get(key) {
        None | Some(Value::Null) => parse(None),
        Some(Value::Object(inner)) => parse(Some(inner)),
        Some(_) => Err(format!("{label} {key} must be an object or null")),
    }
}

pub fn record(entries: Vec<(&str, Value)>) -> Value {
    ordered(entries)
}

pub fn id_of<'a>(item: &'a Value, key: &str) -> &'a str {
    item.get(key).and_then(Value::as_str).unwrap_or("")
}

pub fn python_truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(flag) => *flag,
        Value::Number(_) => numeric(value) != 0.0,
        Value::String(text) => !text.is_empty(),
        Value::Array(items) => !items.is_empty(),
        Value::Object(entries) => !entries.is_empty(),
    }
}
