use dataviz_pycompat::strip_brackets as clean;
use serde::de::{MapAccess, Visitor};
use serde::{Deserialize, Deserializer};
use serde_json::{Map, Value, json, value::RawValue};
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::io::{self, Write};
use std::time::{Duration, Instant};
pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
pub const MAX_BYTES: usize = 64 * 1024 * 1024;
pub const MAX_NODES: usize = 4_000_000;
pub const MAX_DEPTH: usize = 120;
pub const MAX_NESTING: usize = 48;
pub const MAX_STRING: usize = 262_144;
const MAX_LISTED: usize = 4096;
const MAX_WRITTEN_OUT: usize = 4096;
const PROTOCOL: &str = "dataviz.source_semantic.v1";
struct Pairs<'a>(Vec<(String, &'a RawValue)>);

impl<'de> Deserialize<'de> for Pairs<'de> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        struct ObjectVisitor;
        impl<'de> Visitor<'de> for ObjectVisitor {
            type Value = Pairs<'de>;
            fn expecting(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
                formatter.write_str("bounded JSON object")
            }
            fn visit_map<A: MapAccess<'de>>(
                self,
                mut access: A,
            ) -> std::result::Result<Self::Value, A::Error> {
                let mut pairs = Vec::new();
                let mut keys = HashSet::new();
                while let Some((key, value)) = access.next_entry::<String, &RawValue>()? {
                    if pairs.len() >= MAX_NODES
                        || key.len() > MAX_STRING
                        || !keys.insert(key.clone())
                    {
                        return Err(serde::de::Error::custom("invalid object"));
                    }
                    pairs.push((key, value));
                }
                Ok(Pairs(pairs))
            }
        }
        deserializer.deserialize_map(ObjectVisitor)
    }
}

pub fn preflight(input: &[u8]) -> Result<()> {
    if input.is_empty() || input.len() > MAX_BYTES {
        return Err("byte bound".into());
    }
    let mut quoted = false;
    let mut escaped = false;
    let mut depth = 0_usize;
    let mut nodes = 1_usize;
    for byte in input {
        if quoted {
            if escaped {
                escaped = false;
            } else if *byte == b'\\' {
                escaped = true;
            } else if *byte == b'"' {
                quoted = false;
            }
        } else {
            match byte {
                b'"' => quoted = true,
                b'{' | b'[' => {
                    depth += 1;
                    nodes += 1;
                }
                b'}' | b']' => {
                    depth = depth.checked_sub(1).ok_or("invalid nesting")?;
                }
                b',' | b':' => nodes += 1,
                _ => {}
            }
            if depth > MAX_DEPTH || nodes > MAX_NODES {
                return Err("structural bound".into());
            }
        }
    }
    if quoted || depth != 0 {
        return Err("invalid JSON".into());
    }
    Ok(())
}

fn strict(raw: &RawValue, depth: usize, nodes: &mut usize) -> Result<Value> {
    *nodes += 1;
    if depth > MAX_DEPTH || *nodes > MAX_NODES {
        return Err("structural bound".into());
    }
    match raw.get().as_bytes().first() {
        Some(b'{') => {
            let pairs: Pairs<'_> = serde_json::from_str(raw.get())?;
            let mut result = Map::new();
            for (key, value) in pairs.0 {
                result.insert(key, strict(value, depth + 1, nodes)?);
            }
            Ok(Value::Object(result))
        }
        Some(b'[') => {
            let values: Vec<&RawValue> = serde_json::from_str(raw.get())?;
            let mut result = Vec::new();
            for value in values {
                result.push(strict(value, depth + 1, nodes)?);
            }
            Ok(Value::Array(result))
        }
        _ => {
            let value: Value = serde_json::from_str(raw.get())?;
            match &value {
                Value::String(text) if text.len() > MAX_STRING => return Err("string bound".into()),
                Value::Number(number) if number.to_string().len() > 1024 => {
                    return Err("number bound".into());
                }
                Value::Number(number)
                    if !number.is_i64()
                        && !number.is_u64()
                        && number.to_string().contains(['.', 'e', 'E'])
                        && !number.as_f64().is_some_and(f64::is_finite) =>
                {
                    return Err("nonfinite".into());
                }
                _ => {}
            }
            Ok(value)
        }
    }
}

pub fn parse(input: &[u8]) -> Result<Value> {
    preflight(input)?;
    let raw: &RawValue = serde_json::from_slice(input)?;
    strict(raw, 0, &mut 0)
}

fn shape(value: &Value, names: &[&str]) -> Result<()> {
    let object = value.as_object().ok_or("object required")?;
    if object.len() != names.len() || names.iter().any(|key| !object.contains_key(*key)) {
        return Err("closed shape".into());
    }
    Ok(())
}
fn text<'a>(value: &'a Value, key: &str) -> Result<&'a str> {
    value[key].as_str().ok_or_else(|| "string required".into())
}
fn array<'a>(value: &'a Value, key: &str, cap: usize) -> Result<&'a [Value]> {
    let items = value[key].as_array().ok_or("array required")?;
    if items.len() > cap {
        return Err("collection bound".into());
    }
    Ok(items)
}
fn tagged(value: &Value, depth: usize) -> Result<()> {
    if depth > MAX_NESTING {
        return Err("scalar depth".into());
    }
    let pair = value.as_array().ok_or("tagged scalar")?;
    if pair.len() != 2 {
        return Err("scalar pair".into());
    }
    let payload = &pair[1];
    match pair[0].as_str().ok_or("scalar tag")? {
        "null" if payload.is_null() => (),
        "boolean" if payload.is_boolean() => (),
        "string" if payload.is_string() => (),
        "integer" => {
            let raw = payload.as_str().ok_or("integer string")?;
            let digits = raw.strip_prefix('-').unwrap_or(raw);
            if digits.is_empty()
                || raw.len() > 1024
                || !digits.bytes().all(|b| b.is_ascii_digit())
                || (digits.len() > 1 && digits.starts_with('0'))
                || raw == "-0"
            {
                return Err("integer encoding".into());
            }
        }
        "decimal" => {
            let raw = payload.as_str().ok_or("decimal string")?;
            if raw.len() > 64 || !raw.parse::<f64>().is_ok_and(f64::is_finite) {
                return Err("float encoding".into());
            }
        }
        tag @ ("sequence" | "tuple" | "mapping") => {
            let values = payload.as_array().ok_or("scalar collection")?;
            let mut keys = HashSet::new();
            for item in values {
                if tag != "mapping" {
                    tagged(item, depth + 1)?;
                } else {
                    let entry = item.as_array().ok_or("mapping pair")?;
                    if entry.len() != 2 {
                        return Err("mapping pair length".into());
                    }
                    tagged(&entry[0], depth + 1)?;
                    tagged(&entry[1], depth + 1)?;
                    if !keys.insert(serde_json::to_string(&entry[0])?) {
                        return Err("duplicate scalar key".into());
                    }
                }
            }
        }
        _ => return Err("invalid scalar".into()),
    }
    Ok(())
}
fn expression(value: &Value, depth: usize) -> Result<()> {
    if depth > MAX_NESTING {
        return Err("expression depth".into());
    }
    shape(
        value,
        &[
            "kind",
            "value",
            "data_type",
            "name",
            "entity",
            "op",
            "distinct",
            "children",
        ],
    )?;
    for key in ["kind", "data_type", "name", "entity", "op"] {
        text(value, key)?;
    }
    value["distinct"].as_bool().ok_or("boolean required")?;
    tagged(&value["value"], 0)?;
    if ![
        "literal",
        "field_ref",
        "parameter_ref",
        "measure_ref",
        "principal",
        "unary",
        "binary",
        "func",
        "agg",
        "modify",
        "conditional",
        "lod",
        "window",
        "lookup_map",
        "set_membership",
        "opaque",
    ]
    .contains(&text(value, "kind")?)
    {
        return Err("expression kind".into());
    }
    for child in array(value, "children", 65_536)? {
        expression(child, depth + 1)?;
    }
    let kind = text(value, "kind")?;
    let name = text(value, "name")?;
    let count = array(value, "children", 65_536)?.len();
    let tag = value["value"][0].as_str().ok_or("value tag")?;
    if ![
        "string",
        "integer",
        "decimal",
        "boolean",
        "date",
        "datetime",
        "timestamp",
        "time",
        "binary",
        "variant",
        "unknown",
    ]
    .contains(&text(value, "data_type")?)
    {
        return Err("expression data type".into());
    }
    if !["literal", "lookup_map", "set_membership", "window"].contains(&kind) && tag != "null" {
        return Err("unexpected expression value".into());
    }
    let valid = match kind {
        "literal" => count == 0 && scalar(&value["value"], true),
        "field_ref" | "parameter_ref" | "measure_ref" => count == 0 && !name.is_empty(),
        "principal" => count == 0,
        "unary" => count == 1 && ["neg", "not"].contains(&text(value, "op")?),
        "binary" => {
            count == 2
                && [
                    "add", "sub", "mul", "div", "mod", "concat", "eq", "ne", "lt", "le", "gt",
                    "ge", "and", "or",
                ]
                .contains(&text(value, "op")?)
        }
        "func" => [
            "abs",
            "round",
            "floor",
            "ceil",
            "coalesce",
            "is_blank",
            "lower",
            "upper",
            "substring",
            "length",
            "trim",
            "year",
            "month",
            "day",
            "quarter",
            "hour",
            "minute",
            "second",
            "date_add",
            "date_diff",
            "parse_date",
            "parse_datetime",
            "date_trunc",
            "today",
            "now",
            "cast",
            "contains",
            "regexp_extract",
            "regexp_replace",
            "split",
            "to_string",
            "to_integer",
        ]
        .contains(&name),
        "agg" => {
            (1..=2).contains(&count)
                && [
                    "sum",
                    "avg",
                    "count",
                    "count_distinct",
                    "min",
                    "max",
                    "median",
                ]
                .contains(&name)
        }
        "modify" => count > 0,
        "conditional" => count == 3,
        "lod" => count > 0 && ["fixed", "include", "exclude"].contains(&name),
        "window" => {
            ["lookup", "min", "max", "sum", "size"].contains(&name)
                && (tag == "null" || tag == "mapping")
        }
        "lookup_map" => {
            count == 0
                && !name.is_empty()
                && tag == "mapping"
                && value["value"][1].as_array().is_some_and(|items| {
                    items
                        .iter()
                        .all(|pair| scalar(&pair[0], false) && scalar(&pair[1], true))
                })
        }
        "set_membership" => {
            count == 0
                && !name.is_empty()
                && !text(value, "entity")?.is_empty()
                && (tag == "null"
                    || (["sequence", "tuple"].contains(&tag)
                        && value["value"][1]
                            .as_array()
                            .is_some_and(|items| items.iter().all(|item| scalar(item, true)))))
        }
        _ => false,
    };
    if !valid {
        return Err("expression contract".into());
    }
    Ok(())
}

fn is_oversized(tagged: &Value) -> bool {
    tagged[1]
        .as_array()
        .is_some_and(|items| items.len() > MAX_LISTED)
}
fn lists_too_much(expression: &Value) -> bool {
    is_oversized(&expression["value"])
        || expression["children"]
            .as_array()
            .is_some_and(|children| children.iter().any(lists_too_much))
}
fn scalar(value: &Value, nullable: bool) -> bool {
    value[0].as_str().is_some_and(|tag| {
        ["boolean", "integer", "decimal", "string"].contains(&tag) || (nullable && tag == "null")
    })
}
#[derive(Clone, Copy, PartialEq)]
enum SetRule {
    Listed,
    AllButListed,
    Everything,
    Computed,
}

struct SetDefinition {
    target: String,
    members: Value,
    rule: SetRule,
}

fn set_functions(value: &Value, depth: usize, found: &mut Vec<String>) -> Result<()> {
    if value.is_null() {
        return Ok(());
    }
    if depth > MAX_NESTING {
        return Err("set depth".into());
    }
    shape(value, &["function", "children"])?;
    let function = text(value, "function")?.to_lowercase();
    if !function.is_empty() {
        found.push(function);
    }
    for child in array(value, "children", 65_536)? {
        set_functions(child, depth + 1, found)?;
    }
    Ok(())
}

fn set_rule(value: &Value) -> Result<SetRule> {
    let mut functions = Vec::new();
    set_functions(value, 0, &mut functions)?;
    let functions: Vec<&str> = functions.iter().map(String::as_str).collect();
    let listed = |rest: &[&str]| {
        rest.iter()
            .all(|function| matches!(*function, "member" | "union" | "empty-level"))
    };
    Ok(match functions.as_slice() {
        ["level-members"] => SetRule::Everything,
        ["except", "level-members", rest @ ..] if !rest.is_empty() && listed(rest) => {
            SetRule::AllButListed
        }
        functions if listed(functions) => SetRule::Listed,
        _ => SetRule::Computed,
    })
}
const CHILD_KEYS: [&str; 16] = [
    "index",
    "kind",
    "name",
    "datatype",
    "role",
    "aggregation",
    "is_set",
    "security",
    "target",
    "members",
    "raw_set",
    "default",
    "supported",
    "failed",
    "proof",
    "format_string",
];
fn validate(request: &Value) -> Result<()> {
    shape(request, &["protocol", "name", "datasources"])?;
    if text(request, "protocol")? != PROTOCOL {
        return Err("protocol".into());
    }
    text(request, "name")?;
    let mut count = 0;
    let mut indices = HashSet::new();
    for ds in array(request, "datasources", 1024)? {
        shape(ds, &["name", "children"])?;
        text(ds, "name")?;
        for child in array(ds, "children", 65_536)? {
            count += 1;
            if count > 262_144 {
                return Err("source item bound".into());
            }
            let is_formatted = child.get("format_string").is_some();
            shape(
                child,
                &CHILD_KEYS[..CHILD_KEYS.len() - usize::from(!is_formatted)],
            )?;
            if is_formatted {
                text(child, "format_string")?;
            }
            let index = child["index"].as_u64().ok_or("index")?;
            if index == 0 || !indices.insert(index) {
                return Err("duplicate index".into());
            }
            for key in ["kind", "name", "datatype", "role", "aggregation", "target"] {
                text(child, key)?;
            }
            if !["field", "calculation", "parameter"].contains(&text(child, "kind")?) {
                return Err("source kind".into());
            }
            for key in ["is_set", "security", "supported", "failed"] {
                child[key].as_bool().ok_or("boolean required")?;
            }
            tagged(&child["members"], 0)?;
            tagged(&child["default"], 0)?;
            set_rule(&child["raw_set"])?;
            if !child["proof"].is_null() {
                expression(&child["proof"], 0)?;
            }
        }
    }
    Ok(())
}
struct Budget {
    bytes: usize,
    nodes: usize,
    deadline: Instant,
}
impl Budget {
    fn new() -> Self {
        Self {
            bytes: 0,
            nodes: 0,
            deadline: Instant::now() + Duration::from_secs(60),
        }
    }
    fn charge(&mut self, bytes: usize, nodes: usize) -> Result<()> {
        self.bytes = self.bytes.checked_add(bytes).ok_or("output overflow")?;
        self.nodes = self.nodes.checked_add(nodes).ok_or("work overflow")?;
        if self.bytes > MAX_BYTES {
            return Err("output byte budget".into());
        }
        if self.nodes > MAX_NODES {
            return Err("output node budget".into());
        }
        if self
            .nodes
            .saturating_mul(512)
            .saturating_add(self.bytes.saturating_mul(8))
            > 1536 * 1024 * 1024
        {
            return Err("output memory estimate".into());
        }
        if Instant::now() > self.deadline {
            return Err("deadline budget".into());
        }
        Ok(())
    }
    fn reserve(&mut self, value: &Value) -> Result<()> {
        self.charge(32, 1)?;
        match value {
            Value::String(s) => self.charge(s.len().saturating_mul(6), 0)?,
            Value::Array(items) => {
                for item in items {
                    self.reserve(item)?;
                }
            }
            Value::Object(items) => {
                for (key, item) in items {
                    self.charge(key.len() * 6 + 8, 0)?;
                    self.reserve(item)?;
                }
            }
            _ => (),
        }
        Ok(())
    }
    fn copy(&mut self, value: &Value) -> Result<Value> {
        self.reserve(value)?;
        Ok(value.clone())
    }
}
fn datatype(raw: &str) -> &'static str {
    match raw.to_lowercase().as_str() {
        "bool" | "boolean" => "boolean",
        "date" => "date",
        "datetime" => "datetime",
        "integer" | "int" => "integer",
        "real" | "float" | "double" | "number" => "decimal",
        "string" => "string",
        _ => "unknown",
    }
}
fn aggregation(raw: &str) -> Option<&'static str> {
    Some(match raw.trim().to_lowercase().as_str() {
        "average" | "avg" => "avg",
        "count" => "count",
        "countd" | "count distinct" => "count_distinct",
        "median" => "median",
        "min" | "minimum" => "min",
        "max" | "maximum" => "max",
        "" | "sum" => "sum",
        _ => return None,
    })
}
fn expr(kind: &str, name: &str) -> Value {
    json!({"kind":kind,"name":name,"value":["null",null],"data_type":"unknown","entity":"","op":"","distinct":false,"children":[]})
}
fn aggregate(expression: Value, name: &str) -> Value {
    let mut result = expr("agg", name);
    result["children"] = json!([expression]);
    result
}
fn has_aggregate(value: &Value) -> bool {
    ["agg", "lod", "window"].contains(&value["kind"].as_str().unwrap_or_default())
        || value["children"]
            .as_array()
            .is_some_and(|children| children.iter().any(has_aggregate))
}
struct Types {
    entities: HashMap<String, HashMap<String, String>>,
    names: HashMap<String, HashSet<String>>,
    metrics: HashMap<String, String>,
    parameters: HashMap<String, String>,
    declared: HashMap<String, HashSet<String>>,
}
fn resolve_sets(
    value: &Value,
    sets: &HashMap<String, SetDefinition>,
    budget: &mut Budget,
) -> Result<Value> {
    if text(value, "kind")? == "field_ref"
        && text(value, "entity")?.is_empty()
        && let Some(set) = sets.get(text(value, "name")?)
    {
        budget.charge(1024 + set.target.len() * 6, 16)?;
        if set.rule == SetRule::Everything {
            let mut result = expr("literal", "");
            result["value"] = json!(["boolean", true]);
            return Ok(result);
        }
        let mut result = expr("set_membership", text(value, "name")?);
        result["entity"] = json!(set.target);
        result["value"] = budget.copy(&set.members)?;
        if set.rule == SetRule::AllButListed {
            let mut inverse = expr("unary", "");
            inverse["op"] = json!("not");
            inverse["children"] = json!([result]);
            return Ok(inverse);
        }
        return Ok(result);
    }
    budget.charge(32, 1)?;
    let mut object = Map::new();
    for (key, item) in value.as_object().ok_or("expression object")? {
        if key != "children" {
            budget.charge(key.len() * 6 + 8, 0)?;
            object.insert(key.clone(), budget.copy(item)?);
        }
    }
    let mut result = Value::Object(object);
    let mut children = Vec::new();
    for child in array(value, "children", 65_536)? {
        budget.charge(8, 0)?;
        let resolved = resolve_sets(child, sets, budget)?;
        let splits_nothing = text(value, "kind")? == "lod"
            && !children.is_empty()
            && text(&resolved, "kind")? == "literal";
        if !splits_nothing {
            children.push(resolved);
        }
    }
    result["children"] = Value::Array(children);
    Ok(result)
}
fn allocate_metric_name(entity: &str, source: &str, used: &HashSet<String>) -> String {
    if !used.contains(source) {
        return source.to_owned();
    }
    let base = if entity.is_empty() {
        source.to_owned()
    } else {
        format!("{entity}.{source}")
    };
    if !used.contains(&base) {
        return base;
    }
    let mut suffix = 2usize;
    loop {
        let candidate = format!("{base}_{suffix}");
        if !used.contains(&candidate) {
            return candidate;
        }
        suffix += 1;
    }
}
struct MetricScope<'a> {
    owner: &'a str,
    current: &'a str,
    source: &'a str,
    entity: Option<&'a HashMap<String, String>>,
    metrics: &'a HashMap<String, HashMap<String, String>>,
}
impl MetricScope<'_> {
    fn target<'t>(&'t self, name: &str, types: &'t Types) -> Option<&'t str> {
        if name == self.current || (!self.source.is_empty() && name == self.source) {
            return None;
        }
        let is_declared = types
            .declared
            .get(self.owner)
            .is_some_and(|names| names.contains(name));
        self.entity
            .and_then(|metrics| metrics.get(name))
            .or_else(|| {
                types
                    .metrics
                    .get_key_value(name)
                    .filter(|_| !is_declared)
                    .map(|(metric, _)| metric)
            })
            .map(String::as_str)
            .filter(|target| *target != self.current)
    }
}
fn finish_foreign(value: &mut Value, scope: &MetricScope<'_>, types: &Types) -> Result<()> {
    let name = text(value, "name")?;
    let entity = text(value, "entity")?;
    let known = |items: &HashMap<String, HashMap<String, String>>| {
        items.get(entity).and_then(|items| items.get(name)).cloned()
    };
    if let Some(data_type) = known(&types.entities) {
        value["data_type"] = json!(data_type);
    } else if let Some(target) = known(scope.metrics) {
        let data_type = types.metrics.get(&target).cloned();
        *value = expr("measure_ref", &target);
        value["data_type"] = json!(data_type.as_deref().unwrap_or("unknown"));
    }
    Ok(())
}
fn finish(value: &mut Value, scope: &MetricScope<'_>, types: &Types) -> Result<()> {
    for child in value["children"]
        .as_array_mut()
        .ok_or("expression children")?
    {
        finish(child, scope, types)?;
    }
    if text(value, "kind")? == "field_ref" && !text(value, "entity")?.is_empty() {
        return finish_foreign(value, scope, types);
    }
    if text(value, "kind")? == "field_ref" {
        let name = text(value, "name")?.to_owned();
        if let Some(target) = scope.target(&name, types) {
            *value = expr("measure_ref", target);
        }
    }
    let name = text(value, "name")?.to_owned();
    if text(value, "data_type")? != "unknown" {
        return Ok(());
    }
    let resolved = match text(value, "kind")? {
        "literal" => match value["value"][0].as_str().unwrap_or_default() {
            "boolean" => "boolean",
            "integer" => "integer",
            "decimal" => "decimal",
            "string" => "string",
            _ => "unknown",
        },
        "parameter_ref" => types
            .parameters
            .get(&name)
            .map(String::as_str)
            .unwrap_or("unknown"),
        "measure_ref" => types
            .metrics
            .get(&name)
            .map(String::as_str)
            .unwrap_or("unknown"),
        "field_ref" => types
            .names
            .get(&name)
            .filter(|items| items.len() == 1)
            .and_then(|items| items.iter().next())
            .map(String::as_str)
            .unwrap_or("unknown"),
        "set_membership" => "boolean",
        "binary"
            if ["eq", "ne", "lt", "le", "gt", "ge", "and", "or"].contains(&text(value, "op")?) =>
        {
            "boolean"
        }
        "binary" if text(value, "op")? == "concat" => "string",
        _ => "unknown",
    };
    value["data_type"] = json!(resolved);
    Ok(())
}
struct Origin {
    source: String,
    aggregation: Option<&'static str>,
}
fn reads_total<'t>(
    value: &Value,
    scope: &'t MetricScope<'_>,
    types: &'t Types,
    read: &mut Vec<&'t str>,
) -> bool {
    match value["kind"].as_str().unwrap_or_default() {
        "agg" | "window" => true,
        "lod" => false,
        "field_ref" => {
            let name = value["name"].as_str().unwrap_or_default();
            if value["entity"] == "" {
                read.extend(scope.target(name, types));
            }
            false
        }
        _ => value["children"].as_array().is_some_and(|children| {
            children
                .iter()
                .any(|child| reads_total(child, scope, types, read))
        }),
    }
}
fn find_totals(
    metrics: &[Value],
    origins: &[Origin],
    known: &HashMap<String, HashMap<String, String>>,
    types: &Types,
) -> Result<HashSet<String>> {
    let mut readers: HashMap<String, Vec<&str>> = HashMap::new();
    let mut pending = Vec::new();
    for (metric, origin) in metrics.iter().zip(origins) {
        let name = text(metric, "name")?;
        let owner = text(metric, "entity")?;
        let scope = MetricScope {
            owner,
            current: name,
            source: &origin.source,
            entity: known.get(owner),
            metrics: known,
        };
        let mut read = Vec::new();
        if reads_total(&metric["expression"], &scope, types, &mut read) {
            pending.push(name);
        }
        for target in read {
            readers.entry(target.to_owned()).or_default().push(name);
        }
    }
    let mut totals = HashSet::new();
    while let Some(name) = pending.pop() {
        if totals.insert(name.to_owned()) {
            pending.extend(readers.remove(name).unwrap_or_default());
        }
    }
    Ok(totals)
}
struct Expansion<'a> {
    entity: &'a str,
    totals: &'a HashMap<&'a str, &'a Value>,
    trail: Vec<&'a str>,
    room: usize,
}
impl<'a> Expansion<'a> {
    fn total(&self, value: &Value) -> Option<(&'a str, &'a Value)> {
        if value["kind"] != "measure_ref" {
            return None;
        }
        let totals = self.totals;
        totals
            .get_key_value(value["name"].as_str()?)
            .map(|(name, metric)| (*name, *metric))
            .filter(|(_, metric)| metric["entity"] == self.entity)
    }
    fn expand(&mut self, value: &Value, in_lod: bool, depth: usize) -> Option<Value> {
        if !self.trail.is_empty() {
            self.room = self.room.checked_sub(1)?;
            if depth > MAX_NESTING {
                return None;
            }
        }
        if in_lod && let Some((name, metric)) = self.total(value) {
            if self.trail.contains(&name) {
                return None;
            }
            self.trail.push(name);
            let found = self.expand(&metric["expression"], true, depth + 1);
            self.trail.pop();
            return found;
        }
        let is_lod = value["kind"] == "lod";
        let mut out = Map::new();
        for (key, item) in value.as_object()? {
            let item = if key == "children" {
                let mut children = Vec::new();
                for (index, child) in item.as_array()?.iter().enumerate() {
                    let in_lod = in_lod || (is_lod && index == 0);
                    children.push(self.expand(child, in_lod, depth + 1)?);
                }
                Value::Array(children)
            } else {
                item.clone()
            };
            out.insert(key.clone(), item);
        }
        Some(Value::Object(out))
    }
}
fn has_lod(value: &Value) -> bool {
    value["kind"] == "lod"
        || value["children"]
            .as_array()
            .is_some_and(|children| children.iter().any(has_lod))
}
fn expand_lods(
    entities: &mut [Value],
    metrics: &mut Vec<Value>,
    totals: &HashSet<String>,
    budget: &mut Budget,
) -> Result<()> {
    let known: HashMap<&str, &Value> = metrics
        .iter()
        .filter_map(|metric| Some((metric["name"].as_str()?, metric)))
        .filter(|(name, _)| totals.contains(*name))
        .collect();
    let mut expanded = |item: &Value, entity: &str| -> Result<Option<Value>> {
        let found = Expansion {
            entity,
            totals: &known,
            trail: Vec::new(),
            room: MAX_WRITTEN_OUT,
        }
        .expand(&item["expression"], false, 0);
        if let Some(found) = &found {
            budget.reserve(found)?;
        }
        Ok(found)
    };
    for entity in entities {
        let owner = text(entity, "name")?.to_owned();
        let mut fields = Vec::new();
        for mut field in std::mem::take(entity["fields"].as_array_mut().ok_or("fields")?) {
            if has_lod(&field["expression"]) {
                let Some(found) = expanded(&field, &owner)? else {
                    continue;
                };
                field["expression"] = found;
            }
            fields.push(field);
        }
        entity["fields"] = Value::Array(fields);
    }
    let mut found = Vec::new();
    for metric in metrics.iter().filter(|item| has_lod(&item["expression"])) {
        found.push(expanded(metric, text(metric, "entity")?)?);
    }
    let mut found = found.into_iter();
    metrics.retain_mut(|metric| {
        if !has_lod(&metric["expression"]) {
            return true;
        }
        let Some(expression) = found.next().flatten() else {
            return false;
        };
        metric["expression"] = expression;
        true
    });
    Ok(())
}
fn model_field(name: &str, data_type: &str, source_column: &str, expression: &Value) -> Value {
    json!({"name":name,"data_type":data_type,"is_key":false,"nullable":true,"hidden":false,"description":"","source_column":source_column,"expression":expression})
}
fn keep_as_field(
    metric: &Value,
    source: &str,
    entities: &mut [Value],
    known: &mut HashMap<String, HashMap<String, String>>,
    types: &mut Types,
) -> Result<()> {
    let owner = text(metric, "entity")?;
    let data_type = text(metric, "data_type")?;
    if let Some(names) = known.get_mut(owner) {
        names.remove(source);
    }
    types.metrics.remove(text(metric, "name")?);
    types
        .names
        .entry(source.to_owned())
        .or_default()
        .insert(data_type.to_owned());
    types
        .entities
        .entry(owner.to_owned())
        .or_default()
        .insert(source.to_owned(), data_type.to_owned());
    let entity = entities.iter_mut().find(|entity| entity["name"] == owner);
    entity
        .and_then(|entity| entity["fields"].as_array_mut())
        .ok_or("fields")?
        .push(model_field(source, data_type, "", &metric["expression"]));
    Ok(())
}
fn metric_exists(
    metrics: &HashMap<String, HashMap<String, String>>,
    entity: &str,
    name: &str,
) -> bool {
    metrics
        .get(entity)
        .is_some_and(|items| items.contains_key(name))
}
pub fn compile(request: &Value) -> Result<Value> {
    validate(request)?;
    let mut budget = Budget::new();
    budget.charge(2048 + text(request, "name")?.len() * 6, 40)?;
    let mut field_types = HashMap::new();
    let mut sets = HashMap::new();
    for ds in array(request, "datasources", 1024)? {
        for child in array(ds, "children", 65_536)? {
            let name = clean(text(child, "name")?).to_owned();
            if text(child, "kind")? == "field" {
                field_types.insert(name.clone(), datatype(text(child, "datatype")?));
            }
            if text(child, "kind")? == "parameter"
                && child["is_set"] == true
                && child["security"] == false
            {
                let rule = if is_oversized(&child["members"]) {
                    SetRule::Computed
                } else {
                    set_rule(&child["raw_set"])?
                };
                let members = match rule {
                    SetRule::Computed | SetRule::Everything => json!(["null", null]),
                    _ => budget.copy(&child["members"])?,
                };
                sets.insert(
                    name,
                    SetDefinition {
                        target: text(child, "target")?.to_owned(),
                        members,
                        rule,
                    },
                );
            }
        }
    }
    let mut entities = Vec::new();
    let mut metrics = Vec::new();
    let mut parameters = Vec::new();
    let mut origins = Vec::new();
    let mut used_metric_names = HashSet::new();
    let mut metrics_by_entity: HashMap<String, HashMap<String, String>> = HashMap::new();
    let mut declared: HashMap<String, HashSet<String>> = HashMap::new();
    let mut seen_parameters = HashSet::new();
    for ds in array(request, "datasources", 1024)? {
        let entity = clean(text(ds, "name")?);
        budget.charge(512 + entity.len() * 6, 12)?;
        let mut fields = Vec::new();
        let mut has_calc = false;
        for child in array(ds, "children", 65_536)? {
            let name = clean(text(child, "name")?);
            budget.charge(1024 + name.len() * 24 + entity.len() * 6, 40)?;
            let kind = text(child, "kind")?;
            let dt = datatype(text(child, "datatype")?);
            let role = text(child, "role")?.to_lowercase();
            has_calc |= kind == "calculation";
            if kind != "parameter" {
                declared
                    .entry(entity.to_owned())
                    .or_default()
                    .insert(name.to_owned());
            }
            let expression;
            match kind {
                "field" => {
                    if name
                        .to_lowercase()
                        .starts_with("__tableau_internal_object_id__")
                    {
                        continue;
                    }
                    fields.push(model_field(name, dt, name, &Value::Null));
                    if role != "measure"
                        || metric_exists(&metrics_by_entity, entity, name)
                        || aggregation(text(child, "aggregation")?).is_none()
                    {
                        continue;
                    }
                    expression = expr("field_ref", name);
                }
                "calculation" => {
                    if metric_exists(&metrics_by_entity, entity, name)
                        || child["supported"] == false
                        || lists_too_much(&child["proof"])
                    {
                        continue;
                    }
                    if child["failed"] == true {
                        return Ok(
                            json!({"protocol":PROTOCOL,"status":"calculation_error","index":child["index"]}),
                        );
                    }
                    expression = resolve_sets(&child["proof"], &sets, &mut budget)?;
                    if role == "dimension" {
                        fields.push(model_field(name, dt, "", &expression));
                        continue;
                    }
                }
                "parameter" => {
                    if child["security"] == true || !seen_parameters.insert(name.to_owned()) {
                        continue;
                    }
                    let is_set = child["is_set"] == true;
                    let (parameter_type, default) = if is_set {
                        let set = sets.get(name).ok_or("missing set")?;
                        (
                            *field_types.get(&set.target).unwrap_or(&"unknown"),
                            budget.copy(&set.members)?,
                        )
                    } else {
                        (dt, budget.copy(&child["default"])?)
                    };
                    parameters.push(json!({"name":name,"data_type":parameter_type,"is_set":is_set,"default_value":default,"allowed_values":[],"expression":null,"description":""}));
                    continue;
                }
                _ => return Err("source kind".into()),
            }
            let export_name = allocate_metric_name(entity, name, &used_metric_names);
            let format = child["format_string"].as_str().unwrap_or_default();
            budget.charge((export_name.len() + format.len()) * 6, 0)?;
            used_metric_names.insert(export_name.clone());
            metrics_by_entity
                .entry(entity.to_owned())
                .or_default()
                .insert(name.to_owned(), export_name.clone());
            origins.push(Origin {
                source: name.to_owned(),
                aggregation: aggregation(text(child, "aggregation")?),
            });
            metrics.push(json!({"name":export_name,"expression":expression,"entity":entity,"data_type":dt,"format_string":format,"description":"","hidden":false}));
        }
        if !fields.is_empty() || has_calc {
            entities.push(
                json!({"name":entity,"fields":fields,"grain":null,"description":"","hidden":false}),
            );
        }
    }
    let mut types = Types {
        entities: HashMap::new(),
        names: HashMap::new(),
        metrics: HashMap::new(),
        parameters: HashMap::new(),
        declared,
    };
    for entity in &entities {
        let mut fields = HashMap::new();
        for field in array(entity, "fields", 4096)? {
            let name = text(field, "name")?.to_owned();
            let dt = text(field, "data_type")?.to_owned();
            fields.insert(name.clone(), dt.clone());
            types.names.entry(name).or_default().insert(dt);
        }
        types
            .entities
            .insert(text(entity, "name")?.to_owned(), fields);
    }
    for item in &metrics {
        types.metrics.insert(
            text(item, "name")?.to_owned(),
            text(item, "data_type")?.to_owned(),
        );
    }
    for item in &parameters {
        types.parameters.insert(
            text(item, "name")?.to_owned(),
            text(item, "data_type")?.to_owned(),
        );
    }
    let totals = find_totals(&metrics, &origins, &metrics_by_entity, &types)?;
    let mut settled = Vec::new();
    for (mut metric, origin) in metrics.into_iter().zip(origins) {
        if !totals.contains(text(&metric, "name")?) && !has_aggregate(&metric["expression"]) {
            let Some(function) = origin.aggregation else {
                keep_as_field(
                    &metric,
                    &origin.source,
                    &mut entities,
                    &mut metrics_by_entity,
                    &mut types,
                )?;
                continue;
            };
            let expression = &mut metric["expression"];
            *expression = aggregate(expression.take(), function);
            if function.starts_with("count") {
                metric["format_string"] = json!("");
            }
        }
        settled.push((metric, origin.source));
    }
    for (item, source) in &mut settled {
        let name = text(item, "name")?.to_owned();
        let owner = text(item, "entity")?.to_owned();
        let scope = MetricScope {
            owner: &owner,
            current: &name,
            source,
            entity: metrics_by_entity.get(&owner),
            metrics: &metrics_by_entity,
        };
        finish(&mut item["expression"], &scope, &types)?;
    }
    for entity in &mut entities {
        let owner = text(entity, "name")?.to_owned();
        let scope = MetricScope {
            owner: &owner,
            current: "",
            source: "",
            entity: metrics_by_entity.get(&owner),
            metrics: &metrics_by_entity,
        };
        for field in entity["fields"].as_array_mut().ok_or("fields")? {
            if !field["expression"].is_null() {
                finish(&mut field["expression"], &scope, &types)?;
            }
        }
    }
    let mut metrics: Vec<Value> = settled.into_iter().map(|(metric, _)| metric).collect();
    expand_lods(&mut entities, &mut metrics, &totals, &mut budget)?;
    Ok(json!({"protocol":PROTOCOL,"status":"ok","model":{
        "schema_version":"2.0.0","name":request["name"],"entities":entities,"relationships":[],"metrics":metrics,"parameters":parameters,"filters":[],"rls_intents":[],"description":"Compiled directly from Tableau SourceAST."
    }}))
}
struct Writer(Vec<u8>);
impl Write for Writer {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() > MAX_BYTES - self.0.len() {
            return Err(io::Error::other("output bound"));
        }
        self.0.extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
pub fn execute(input: &[u8]) -> Result<Vec<u8>> {
    let output = compile(&parse(input)?)?;
    let mut writer = Writer(Vec::new());
    serde_json::to_writer(&mut writer, &output)?;
    Ok(writer.0)
}
pub fn execute_bytes(input: &[u8]) -> Vec<u8> {
    execute(input).unwrap_or_else(|_| {
        br#"{"protocol":"dataviz.source_semantic.v1","status":"error"}"#.to_vec()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn group(function: &str, children: Value) -> Value {
        json!({"function": function, "children": children})
    }

    fn membership(raw_set: Value) -> (Value, Value) {
        let child = |index: usize, kind: &str, name: &str| {
            json!({"index": index, "kind": kind, "name": name, "datatype": "string",
                "role": "dimension", "aggregation": "sum", "is_set": false, "security": false,
                "target": "", "members": ["null", null], "raw_set": null,
                "default": ["null", null], "supported": true, "failed": false, "proof": null})
        };
        let mut set = child(2, "parameter", "[Chosen]");
        set["is_set"] = json!(true);
        set["target"] = json!("Region");
        set["members"] = json!(["tuple", [["string", "North"]]]);
        set["raw_set"] = group("", json!([raw_set]));
        let mut flag = child(3, "calculation", "[Flag]");
        flag["proof"] = expr("field_ref", "Chosen");
        let request = json!({"protocol": PROTOCOL, "name": "Book", "datasources": [
            {"name": "[ds]", "children": [child(1, "field", "[Region]"), set, flag]},
        ]});
        let response: Value =
            serde_json::from_slice(&execute_bytes(&serde_json::to_vec(&request).unwrap())).unwrap();
        assert_eq!(response["status"], "ok", "{:?}", compile(&request));
        let model = &response["model"];
        let fields = model["entities"][0]["fields"].as_array().unwrap();
        let flag = fields.iter().find(|field| field["name"] == "Flag").unwrap();
        (
            flag["expression"].clone(),
            model["parameters"][0]["default_value"].clone(),
        )
    }

    fn item(index: usize, kind: &str, name: &str) -> Value {
        json!({"index": index, "kind": kind, "name": name, "datatype": "integer",
            "role": "measure", "aggregation": "sum", "is_set": false, "security": false,
            "target": "", "members": ["null", null], "raw_set": null,
            "default": ["null", null], "supported": true, "failed": false, "proof": null})
    }

    fn calculation(index: usize, name: &str, proof: Value) -> Value {
        let mut found = item(index, "calculation", name);
        found["proof"] = proof;
        found
    }

    fn field(name: &str) -> Value {
        expr("field_ref", name)
    }

    fn binary(op: &str, left: Value, right: Value) -> Value {
        let mut found = expr("binary", "");
        found["op"] = json!(op);
        found["children"] = json!([left, right]);
        found
    }

    fn number(value: i64) -> Value {
        let mut found = expr("literal", "");
        found["value"] = json!(["integer", value.to_string()]);
        found
    }

    fn model(sources: &[(&str, Vec<Value>)]) -> Value {
        let datasources: Vec<Value> = sources
            .iter()
            .map(|(name, children)| json!({"name": name, "children": children}))
            .collect();
        let request = json!({"protocol": PROTOCOL, "name": "Book", "datasources": datasources});
        let response = compile(&request).unwrap();
        assert_eq!(response["status"], "ok");
        response["model"].clone()
    }

    fn shown(expression: &Value) -> String {
        let children: Vec<_> = expression["children"]
            .as_array()
            .unwrap()
            .iter()
            .map(shown)
            .collect();
        let own = match expression["kind"].as_str().unwrap() {
            "literal" => expression["value"][1].as_str().unwrap(),
            "measure_ref" => return format!("[{}]", expression["name"].as_str().unwrap()),
            "binary" => expression["op"].as_str().unwrap(),
            _ => expression["name"].as_str().unwrap(),
        };
        if children.is_empty() {
            own.to_owned()
        } else {
            format!("{own}({})", children.join(","))
        }
    }

    fn named(items: &Value, name: &str) -> Option<String> {
        items
            .as_array()
            .unwrap()
            .iter()
            .find(|item| item["name"] == name)
            .map(|item| shown(&item["expression"]))
    }

    fn fixed(body: Value) -> Value {
        let mut found = expr("lod", "fixed");
        found["children"] = json!([body, field("Region")]);
        found
    }

    #[test]
    fn a_calculation_over_a_total_is_not_added_up_again() {
        let mut average = calculation(9, "[Average]", field("Sales"));
        average["aggregation"] = json!("avg");
        let model = model(&[(
            "[ds]",
            vec![
                calculation(1, "[Chain]", binary("mul", field("More"), number(2))),
                calculation(2, "[More]", binary("add", field("Total"), number(1))),
                calculation(3, "[Total]", aggregate(field("Sales"), "sum")),
                item(4, "field", "[Sales]"),
                calculation(5, "[Orders]", aggregate(field("Order"), "count_distinct")),
                calculation(6, "[Ratio]", binary("div", field("Total"), field("Orders"))),
                calculation(7, "[Twice]", binary("mul", field("Ratio"), number(2))),
                calculation(8, "[Row]", binary("mul", field("Sales"), number(2))),
                average,
                calculation(10, "[Half]", binary("div", field("Average"), number(2))),
                calculation(11, "[Left]", binary("add", field("Right"), number(1))),
                calculation(12, "[Right]", binary("add", field("Left"), number(1))),
                calculation(13, "[Fixed]", fixed(aggregate(field("Sales"), "sum"))),
                calculation(14, "[Above]", binary("mul", field("Fixed"), number(2))),
            ],
        )]);
        for (name, expected) in [
            ("Chain", "mul([More],2)"),
            ("More", "add([Total],1)"),
            ("Total", "sum([Sales])"),
            ("Ratio", "div([Total],[Orders])"),
            ("Twice", "mul([Ratio],2)"),
            ("Row", "sum(mul([Sales],2))"),
            ("Average", "avg([Sales])"),
            ("Half", "sum(div([Average],2))"),
            ("Left", "sum(add([Right],1))"),
            ("Right", "sum(add([Left],1))"),
            ("Above", "sum(mul([Fixed],2))"),
        ] {
            let found = named(&model["metrics"], name);
            assert_eq!(found.as_deref(), Some(expected), "{name}");
        }
    }

    #[test]
    fn measures_keep_the_format_of_their_values_but_not_on_their_count() {
        let formatted = |mut found: Value, aggregation: &str, format: Value| {
            found["aggregation"] = json!(aggregation);
            found["format_string"] = format;
            found
        };
        let orders = calculation(4, "[Orders]", aggregate(field("Sales"), "count"));
        let children = vec![
            formatted(item(1, "field", "[Sales]"), "sum", json!("\"$\"#,##0")),
            formatted(item(2, "field", "[Code]"), "count", json!("#,##0.00")),
            formatted(item(3, "field", "[Customer]"), "countd", json!("0.0%")),
            formatted(orders, "sum", json!("#,##0")),
            item(5, "field", "[Profit]"),
        ];
        let model = model(&[("[ds]", children)]);
        let formats: Vec<_> = model["metrics"]
            .as_array()
            .unwrap()
            .iter()
            .map(|metric| metric["format_string"].as_str().unwrap())
            .collect();
        assert_eq!(formats, ["\"$\"#,##0", "", "", "#,##0", ""]);
        let numeric = formatted(item(1, "field", "[Sales]"), "sum", json!(2));
        let request = json!({"protocol": PROTOCOL, "name": "Book", "datasources": [
            {"name": "[ds]", "children": [numeric]},
        ]});
        assert!(compile(&request).is_err());
    }

    #[test]
    fn an_unknown_default_aggregation_never_becomes_a_sum() {
        let unknown = |mut found: Value| {
            found["aggregation"] = json!("stdev");
            found
        };
        let model = model(&[(
            "[ds]",
            vec![
                unknown(item(1, "field", "[Score]")),
                unknown(calculation(
                    2,
                    "[Double]",
                    binary("mul", field("Score"), number(2)),
                )),
                calculation(3, "[Best]", aggregate(field("Double"), "max")),
                calculation(4, "[Total]", aggregate(field("Score"), "sum")),
                unknown(calculation(
                    5,
                    "[More]",
                    binary("add", field("Total"), number(1)),
                )),
            ],
        )]);
        let metrics = model["metrics"].as_array().unwrap();
        let shapes: Vec<_> = metrics
            .iter()
            .map(|metric| shown(&metric["expression"]))
            .collect();
        assert_eq!(shapes, ["max(Double)", "sum(Score)", "add([Total],1)"]);
        let fields = &model["entities"][0]["fields"];
        assert_eq!(fields[0]["expression"], Value::Null);
        let double = named(&json!([fields[1]]), "Double");
        assert_eq!(double.as_deref(), Some("mul(Score,2)"));
    }

    #[test]
    fn a_total_inside_a_level_of_detail_is_written_out() {
        let mut per_region = calculation(5, "[PerRegion]", fixed(field("Total")));
        per_region["role"] = json!("dimension");
        let model = model(&[(
            "[ds]",
            vec![
                item(1, "field", "[Sales]"),
                calculation(2, "[Total]", aggregate(field("Sales"), "sum")),
                calculation(3, "[Orders]", aggregate(field("Order"), "count_distinct")),
                calculation(4, "[Ratio]", binary("div", field("Total"), field("Orders"))),
                per_region,
                calculation(6, "[Mean]", aggregate(fixed(field("Ratio")), "avg")),
                calculation(
                    7,
                    "[Loop]",
                    binary("add", field("Loops"), fixed(field("Loops"))),
                ),
                calculation(8, "[Loops]", binary("add", field("Loop"), field("Total"))),
            ],
        )]);
        let metric = |name: &str| named(&model["metrics"], name);
        let mean = "avg(fixed(div(sum([Sales]),count_distinct(Order)),Region))";
        assert_eq!(metric("Mean").as_deref(), Some(mean));
        assert_eq!(metric("Loop"), None);
        assert_eq!(metric("Loops").as_deref(), Some("add([Loop],[Total])"));
        let fields = &model["entities"][0]["fields"];
        let per_region = named(&json!([fields[1]]), "PerRegion");
        assert_eq!(per_region.as_deref(), Some("fixed(sum([Sales]),Region)"));
    }

    #[test]
    fn a_set_or_group_that_is_too_long_only_loses_itself() {
        let entries = |count: usize| -> Vec<Value> {
            (0..count)
                .map(|index| json!(["string", index.to_string()]))
                .collect()
        };
        for (count, is_kept) in [(4096, true), (4097, false)] {
            let mut set = item(2, "parameter", "[Chosen]");
            set["is_set"] = json!(true);
            set["target"] = json!("Region");
            set["members"] = json!(["tuple", entries(count)]);
            let mut group = expr("lookup_map", "Region");
            let pairs: Vec<Value> = entries(count)
                .into_iter()
                .map(|entry| json!([entry, ["string", "All"]]))
                .collect();
            group["value"] = json!(["mapping", pairs]);
            let mut flag = calculation(3, "[Flag]", field("Chosen"));
            let mut group = calculation(4, "[Group]", group);
            for dimension in [&mut flag, &mut group] {
                dimension["role"] = json!("dimension");
            }
            let children = vec![item(1, "field", "[Region]"), set, flag, group];
            let model = model(&[("[ds]", children)]);
            let fields = model["entities"][0]["fields"].as_array().unwrap();
            let flag = &fields[1]["expression"];
            assert_eq!(flag["kind"], "set_membership");
            assert_eq!(flag["value"][0], if is_kept { "tuple" } else { "null" });
            assert_eq!(model["parameters"][0]["default_value"], flag["value"]);
            assert_eq!(fields.len(), if is_kept { 3 } else { 2 });
        }
    }

    #[test]
    fn a_name_of_the_own_source_never_reads_a_measure_of_another() {
        let mut dimension = item(1, "field", "[Score]");
        dimension["role"] = json!("dimension");
        let mut unread = item(5, "calculation", "[Rank]");
        unread["supported"] = json!(false);
        let model = model(&[
            (
                "[a]",
                vec![
                    dimension,
                    calculation(2, "[Best]", aggregate(field("Score"), "max")),
                    unread,
                    calculation(6, "[Top]", aggregate(field("Rank"), "max")),
                    calculation(7, "[Other]", aggregate(field("Only"), "max")),
                ],
            ),
            (
                "[b]",
                vec![
                    item(3, "field", "[Score]"),
                    item(4, "field", "[Rank]"),
                    item(8, "field", "[Only]"),
                ],
            ),
        ]);
        let shape = |name: &str| named(&model["metrics"], name).unwrap();
        assert_eq!(shape("Best"), "max(Score)");
        assert_eq!(shape("Top"), "max(Rank)");
        assert_eq!(shape("Other"), "max([Only])");
        assert_eq!(shape("Score"), "sum(Score)");
    }

    #[test]
    fn sets_keep_the_rule_that_picks_their_members() {
        let all = || group("level-members", json!([]));
        let member = || group("member", json!([]));
        let listed = json!(["tuple", [["string", "North"]]]);
        let null = json!(["null", null]);

        let (expression, default) = membership(member());
        assert_eq!(expression["kind"], "set_membership");
        assert_eq!((&expression["value"], &default), (&listed, &listed));

        let (expression, default) = membership(all());
        assert_eq!(expression["kind"], "literal");
        assert_eq!(expression["value"], json!(["boolean", true]));
        assert_eq!(default, null);

        let excluded = group("union", json!([member(), member()]));
        let (expression, default) = membership(group("except", json!([all(), excluded])));
        assert_eq!(expression["op"], "not");
        assert_eq!(expression["children"][0]["value"], listed);
        assert_eq!(default, listed);

        let nothing = group("empty-level", json!([]));
        let (expression, _) = membership(group("except", json!([all(), nothing.clone()])));
        assert_eq!(expression["op"], "not");
        let (expression, _) = membership(nothing);
        assert_eq!(expression["kind"], "set_membership");

        for computed in [
            group("end", json!([group("order", json!([all()]))])),
            group("filter", json!([all()])),
            group("except", json!([group("filter", json!([all()])), member()])),
            group("intersect", json!([member(), member()])),
            group("range", json!([])),
            group("union", json!([all(), member()])),
        ] {
            let (expression, default) = membership(computed);
            assert_eq!(expression["kind"], "set_membership");
            assert_eq!((&expression["value"], &default), (&null, &null));
        }
    }
}
