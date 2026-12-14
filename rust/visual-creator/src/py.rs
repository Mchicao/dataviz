use dataviz_pycompat::scalar_text;
use serde_json::{Map, Value};

pub type Res<T> = Result<T, &'static str>;

pub fn py_str(value: &Value) -> Res<String> {
    scalar_text(value).ok_or("unsupported_python_str")
}

pub fn get_or<'a>(map: &'a Map<String, Value>, key: &str, default: &'a Value) -> &'a Value {
    map.get(key).unwrap_or(default)
}

pub fn list_or_empty<'a>(map: &'a Map<String, Value>, key: &str) -> Res<&'a [Value]> {
    match map.get(key) {
        None => Ok(&[]),
        Some(Value::Array(items)) => Ok(items),
        Some(_) => Err("unsupported_sheet_list"),
    }
}

pub fn str_items<'a>(map: &'a Map<String, Value>, key: &str) -> Res<Vec<&'a str>> {
    list_or_empty(map, key)?
        .iter()
        .map(|item| item.as_str().ok_or("unsupported_field_type"))
        .collect()
}

pub fn dedup<'a>(items: impl IntoIterator<Item = &'a str>) -> Vec<&'a str> {
    let mut seen = std::collections::HashSet::new();
    items
        .into_iter()
        .filter(|item| seen.insert(*item))
        .collect()
}
