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
            if values.len() > 4096 {
                return Err("scalar collection bound".into());
            }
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
        "string", "integer", "decimal", "boolean", "date", "datetime", "time", "binary", "variant",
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
                    "add", "sub", "mul", "div", "concat", "eq", "ne", "lt", "le", "gt", "ge",
                    "and", "or",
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
            "date_add",
            "date_diff",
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
        functions
            if functions
                .iter()
                .any(|function| matches!(*function, "end" | "filter" | "except")) =>
        {
            SetRule::Computed
        }
        _ => SetRule::Listed,
    })
}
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
            shape(
                child,
                &[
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
                ],
            )?;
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
fn aggregation(raw: &str) -> &'static str {
    match raw.trim().to_lowercase().as_str() {
        "average" | "avg" => "avg",
        "count" => "count",
        "countd" | "count distinct" => "count_distinct",
        "median" => "median",
        "min" | "minimum" => "min",
        "max" | "maximum" => "max",
        _ => "sum",
    }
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
    current: &'a str,
    source: &'a str,
    entity: Option<&'a HashMap<String, String>>,
    metrics: &'a HashMap<String, HashMap<String, String>>,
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
    let name = text(value, "name")?.to_owned();
    if text(value, "kind")? == "field_ref"
        && name != scope.current
        && (scope.source.is_empty() || name != scope.source)
    {
        let target = scope
            .entity
            .and_then(|metrics| metrics.get(&name))
            .map(String::as_str)
            .or_else(|| types.metrics.contains_key(&name).then_some(name.as_str()));
        if let Some(target) = target.filter(|target| *target != scope.current) {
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
        "field_ref" => {
            let entity = text(value, "entity")?;
            if !entity.is_empty() {
                types
                    .entities
                    .get(entity)
                    .and_then(|items| items.get(&name))
                    .map(String::as_str)
                    .unwrap_or("unknown")
            } else {
                types
                    .names
                    .get(&name)
                    .filter(|items| items.len() == 1)
                    .and_then(|items| items.iter().next())
                    .map(String::as_str)
                    .unwrap_or("unknown")
            }
        }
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
                let rule = set_rule(&child["raw_set"])?;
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
    let mut metric_sources = Vec::new();
    let mut used_metric_names = HashSet::new();
    let mut metrics_by_entity: HashMap<String, HashMap<String, String>> = HashMap::new();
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
            let mut expression;
            match kind {
                "field" => {
                    if name
                        .to_lowercase()
                        .starts_with("__tableau_internal_object_id__")
                    {
                        continue;
                    }
                    fields.push(json!({"name":name,"data_type":dt,"is_key":false,"nullable":true,"hidden":false,"description":"","source_column":name,"expression":null}));
                    if role != "measure" || metric_exists(&metrics_by_entity, entity, name) {
                        continue;
                    }
                    expression = aggregate(
                        expr("field_ref", name),
                        aggregation(text(child, "aggregation")?),
                    );
                }
                "calculation" => {
                    if metric_exists(&metrics_by_entity, entity, name)
                        || child["supported"] == false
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
                        fields.push(json!({"name":name,"data_type":dt,"is_key":false,"nullable":true,"hidden":false,"description":"","source_column":"","expression":expression}));
                        continue;
                    }
                    if !has_aggregate(&expression) {
                        expression =
                            aggregate(expression, aggregation(text(child, "aggregation")?));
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
            budget.charge(export_name.len() * 6, 0)?;
            used_metric_names.insert(export_name.clone());
            metrics_by_entity
                .entry(entity.to_owned())
                .or_default()
                .insert(name.to_owned(), export_name.clone());
            metric_sources.push(name.to_owned());
            metrics.push(json!({"name":export_name,"expression":expression,"entity":entity,"data_type":dt,"format_string":"","description":"","hidden":false}));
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
    for (item, source) in metrics.iter_mut().zip(&metric_sources) {
        let name = text(item, "name")?.to_owned();
        let owner = text(item, "entity")?.to_owned();
        let scope = MetricScope {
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
        ] {
            let (expression, default) = membership(computed);
            assert_eq!(expression["kind"], "set_membership");
            assert_eq!((&expression["value"], &default), (&null, &null));
        }
    }
}
