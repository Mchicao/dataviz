use crate::{Error, INVALID, Result, string, value_error};
use regex::Regex;
use serde::Serialize;
use serde_json::ser::{Formatter, Serializer};
use serde_json::{Map, Value, json};
use std::io::{self, Write};
use std::sync::LazyLock;

static RESOURCE_ID: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\A[A-Za-z0-9_,.-]{1,256}\z").expect("valid resource ID pattern"));

pub fn resource_id(raw: &str) -> Result<String> {
    if matches!(raw, "." | "..") || !RESOURCE_ID.is_match(raw) {
        return Err(value_error("invalid scoped resource identifier"));
    }
    Ok(raw.replace(',', "%2C"))
}

pub fn rich_text(value: &Value, depth: i64) -> String {
    if depth > 12 {
        return String::new();
    }
    match value {
        Value::String(text) => text.clone(),
        Value::Array(items) => items
            .iter()
            .map(|item| rich_text(item, depth + 1))
            .filter(|text| !text.is_empty())
            .collect::<Vec<_>>()
            .join(" "),
        Value::Object(object) => ["plain_text", "text", "content", "rich_text"]
            .iter()
            .find_map(|key| object.get(*key))
            .map_or_else(String::new, |child| rich_text(child, depth + 1)),
        _ => String::new(),
    }
}

fn object(value: &Value) -> Result<&Map<String, Value>> {
    value
        .as_object()
        .ok_or_else(|| value_error("source payload must be an object"))
}

fn object_list(value: &Value) -> Result<Vec<&Map<String, Value>>> {
    value
        .as_array()
        .ok_or_else(|| value_error("source collection must be an array"))?
        .iter()
        .map(object)
        .collect()
}

fn required<'a>(item: &'a Map<String, Value>, key: &str) -> Result<&'a Value> {
    item.get(key)
        .ok_or_else(|| Error::Domain("KeyError", key.into()))
}

fn text(value: Option<&Value>) -> &str {
    value.and_then(Value::as_str).unwrap_or_default()
}

fn optional_text(value: Option<&Value>) -> Option<&str> {
    let raw = text(value);
    (!raw.is_empty()).then_some(raw)
}

fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(value) => *value,
        Value::Number(value) => value.as_f64() != Some(0.0),
        Value::String(value) => !value.is_empty(),
        Value::Array(value) => !value.is_empty(),
        Value::Object(value) => !value.is_empty(),
    }
}

struct PythonJson;

impl Formatter for PythonJson {
    fn begin_array_value<W: ?Sized + Write>(
        &mut self,
        writer: &mut W,
        first: bool,
    ) -> io::Result<()> {
        if first {
            Ok(())
        } else {
            writer.write_all(b", ")
        }
    }

    fn begin_object_key<W: ?Sized + Write>(
        &mut self,
        writer: &mut W,
        first: bool,
    ) -> io::Result<()> {
        self.begin_array_value(writer, first)
    }

    fn begin_object_value<W: ?Sized + Write>(&mut self, writer: &mut W) -> io::Result<()> {
        writer.write_all(b": ")
    }

    fn write_string_fragment<W: ?Sized + Write>(
        &mut self,
        writer: &mut W,
        fragment: &str,
    ) -> io::Result<()> {
        for unit in fragment.encode_utf16() {
            if unit < 127 {
                writer.write_all(&[unit as u8])?;
            } else {
                write!(writer, "\\u{unit:04x}")?;
            }
        }
        Ok(())
    }
}

fn python_json(value: &Value) -> Result<String> {
    let mut body = Vec::new();
    value
        .serialize(&mut Serializer::with_formatter(&mut body, PythonJson))
        .map_err(|_| INVALID)?;
    String::from_utf8(body).map_err(|_| INVALID)
}

pub fn normalize(args: &Value) -> Result<Value> {
    let scope = string(&args["scope"])?;
    let base = string(&args["base"])?;
    let item = object(&args["item"])?;
    match string(&args["kind"])? {
        "jira" => {
            let fields = object(required(item, "fields")?)?;
            let project = object(required(fields, "project")?)?;
            if project.get("key").and_then(Value::as_str) != Some(scope) {
                return Err(value_error(
                    "Jira returned an issue outside the authorized project",
                ));
            }
            let id = text(Some(required(item, "key")?));
            let title = text(fields.get("summary"));
            let status = match fields.get("status") {
                Some(value) => text(object(value)?.get("name")),
                None => "",
            };
            let mut links = Vec::new();
            if let Some(value) = fields.get("issuelinks") {
                for link in object_list(value)? {
                    for direction in ["inwardIssue", "outwardIssue"] {
                        if let Some(value) = link.get(direction) {
                            links.push(text(object(value)?.get("key")));
                        }
                    }
                }
            }
            let description = rich_text(fields.get("description").unwrap_or(&Value::Null), 0);
            let content = format!(
                "{title}\nstatus: {status}\n{description}\nrelated issues: {}",
                links.join(", ")
            );
            Ok(json!([
                id,
                "document",
                title,
                content,
                format!("{base}/browse/{}", resource_id(id)?),
                optional_text(fields.get("updated"))
            ]))
        }
        "dynatrace" => {
            let zones = item
                .get("managementZones")
                .map(object_list)
                .transpose()?
                .unwrap_or_default();
            if !zones.iter().any(|zone| text(zone.get("id")) == scope) {
                return Err(value_error("problem outside authorized management zone"));
            }
            let id = text(Some(required(item, "problemId")?));
            let title = text(item.get("title"));
            let fields = [
                "status",
                "severityLevel",
                "impactLevel",
                "startTime",
                "endTime",
            ];
            let properties = Value::Object(
                fields
                    .into_iter()
                    .map(|key| {
                        (
                            key.to_owned(),
                            item.get(key).cloned().unwrap_or(Value::Null),
                        )
                    })
                    .collect(),
            );
            Ok(json!([
                id,
                "event",
                title,
                format!("{title}\n{}", python_json(&properties)?),
                format!("{base}/api/v2/problems/{}", resource_id(id)?),
                null
            ]))
        }
        "notion" => {
            let id = text(Some(required(item, "id")?));
            let kind = text(Some(required(item, "type")?));
            let mut content = rich_text(item.get(kind).unwrap_or(&Value::Null), 0);
            if item.get("has_children").is_some_and(truthy) {
                content.push_str("\n[child content not retrieved]");
            }
            Ok(json!([
                id,
                "document",
                kind,
                content,
                format!("https://www.notion.so/{}", resource_id(scope)?),
                optional_text(item.get("last_edited_time"))
            ]))
        }
        _ => Err(INVALID),
    }
}
