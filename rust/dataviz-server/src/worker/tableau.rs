use std::collections::{HashMap, HashSet};
use std::path::Path;

use super::{Native, blocking, cache, invoke_explained};
use async_trait::async_trait;
use chrono::Datelike;
use dataviz_ast_render_plan as render_plan;
use dataviz_pycompat::{casefold, float_repr, scalar_text, strip, truthy};
use dataviz_semantic_authoring::safety::scan_properties;
use dataviz_service_core::external_source::RowFilters;
use dataviz_service_core::{ServiceError, ServiceResult};
use dataviz_service_hydration as hydration;
use dataviz_service_migration::{
    dataset::Datasets,
    ports::{SourceAstCompilation, SourceAstCompiler, TableauDatasetMaterializer, TableauPackage},
    source_ast::{SCHEMA_VERSION as SOURCE_AST_SCHEMA_VERSION, SourceAst, SourceNode},
};
use dataviz_service_store::declare_parameters;
use dataviz_source_semantic as source_semantic;
use dataviz_tableau_formula as tableau_formula;
use serde::Deserialize;
use serde_json::{Map, Number, Value, json};

mod blend;

const SOURCE_SEMANTIC_PROTOCOL: &str = "dataviz.source_semantic.v1";
const SEMANTIC_SCHEMA_VERSION: &str = "1.0.0";
const RENDER_PLAN_SCHEMA_VERSION: &str = "2.1.0";
const PRESENTATION_SCHEMA_VERSION: &str = "1.0.0";
const INTERACTION_SCHEMA_VERSION: &str = "1.1.0";
const RENDER_PLAN_DESCRIPTION: &str = "SourceAST-derived neutral DataVIZ render plan";

const DASHBOARD_KEYS: &[&str] = &[
    "controls",
    "hierarchy_navigators",
    "size",
    "style",
    "title_runs",
];
const ZONE_KEYS: &[&str] = &[
    "name",
    "type",
    "type-v2",
    "x",
    "y",
    "w",
    "width",
    "h",
    "height",
    "z_order",
    "floating",
    "hidden",
    "hidden-by-user",
    "id",
    "text_content",
    "dashboard_image",
    "story_points",
    "button",
    "zone_style",
    "text_runs",
    "show-title",
];
const WORKSHEET_KEYS: &[&str] = &[
    "datasources",
    "title",
    "columns",
    "rows",
    "measures",
    "measure_columns",
    "measure_rows",
    "encodings",
    "sorts",
    "formats",
    "mark_type",
    "hidden_window",
    "unread_pills",
    "reference_lines",
    "mixed_detail",
    "disaggregated",
    "measure_values",
    "blended_sources",
    "blend_unavailable",
    "panes",
    "title_runs",
    "style",
];
const FORECAST_KEYS: &[&str] = &[
    "enabled",
    "period",
    "confidence_level",
    "ignore_last",
    "fill_missing",
    "model_family",
    "prediction_intervals",
];
const FILTER_KEYS: &[&str] = &[
    "filter_type",
    "class",
    "type",
    "filter_kind",
    "relative_date",
    "manual_reason",
    "operator",
    "values",
    "context",
];
const ACTION_KEYS: &[&str] = &[
    "auto_clear",
    "command",
    "type",
    "target_url",
    "source_dashboard",
    "source_worksheet",
    "source_excluded",
    "action_kind",
    "activation",
    "aggregation",
    "caption",
    "clear_option",
    "clear_value",
    "command_exclude",
    "command_field_captions",
    "command_special_fields",
    "command_target",
    "navigation_targets",
    "param_selection_clear_set_option",
    "param_source_field",
    "param_target_group",
    "param_target_parameter",
    "set_field",
    "set_mode",
    "url_escape",
];
const ALLOWED_AGG_FUNCS: &[&str] = &[
    "sum",
    "avg",
    "count",
    "count_distinct",
    "min",
    "max",
    "median",
];

fn tagged(value: &Value) -> ServiceResult<Value> {
    match value {
        Value::Null => Ok(json!(["null", Value::Null])),
        Value::Bool(flag) => Ok(json!(["boolean", flag])),
        Value::Number(num) => {
            let text = num.to_string();
            if text.contains(['.', 'e', 'E']) {
                let float = text
                    .parse::<f64>()
                    .ok()
                    .filter(|v| v.is_finite())
                    .ok_or_else(|| ServiceError::internal("Nonfinite number is unsupported."))?;
                let repr = float_repr(float);
                if repr.len() > 64 {
                    return Err(ServiceError::internal(
                        "Decimal value exceeds length limit.",
                    ));
                }
                Ok(json!(["decimal", repr]))
            } else {
                let normalized = if text == "-0" { "0" } else { text.as_str() };
                Ok(json!(["integer", normalized]))
            }
        }
        Value::String(text) => Ok(json!(["string", text])),
        Value::Array(items) => {
            let tagged_items = items
                .iter()
                .map(tagged)
                .collect::<ServiceResult<Vec<_>>>()?;
            Ok(json!(["sequence", tagged_items]))
        }
        Value::Object(map) => {
            let mut entries = Vec::with_capacity(map.len());
            for (k, v) in map {
                entries.push(json!([["string", k], tagged(v)?]));
            }
            Ok(json!(["mapping", entries]))
        }
    }
}

fn tagged_tuple(value: Option<&Value>) -> ServiceResult<Value> {
    let items = match value {
        Some(Value::Array(items)) => items
            .iter()
            .map(tagged)
            .collect::<ServiceResult<Vec<_>>>()?,
        _ => Vec::new(),
    };
    Ok(json!(["tuple", items]))
}

fn untag(value: &Value) -> ServiceResult<Value> {
    let pair = value
        .as_array()
        .filter(|items| items.len() == 2)
        .ok_or_else(|| ServiceError::internal("Tagged value expected."))?;
    let tag = pair[0]
        .as_str()
        .ok_or_else(|| ServiceError::internal("Tagged value tag must be a string."))?;
    let payload = &pair[1];
    match tag {
        "null" if payload.is_null() => Ok(Value::Null),
        "boolean" => payload
            .as_bool()
            .map(Value::Bool)
            .ok_or_else(|| ServiceError::internal("Tagged boolean payload invalid.")),
        "string" => payload
            .as_str()
            .map(|s| Value::String(s.to_owned()))
            .ok_or_else(|| ServiceError::internal("Tagged string payload invalid.")),
        "integer" => {
            let raw = payload
                .as_str()
                .ok_or_else(|| ServiceError::internal("Tagged integer payload invalid."))?;
            let digits = raw.strip_prefix('-').unwrap_or(raw);
            if digits.is_empty()
                || !digits.bytes().all(|b| b.is_ascii_digit())
                || (digits.len() > 1 && digits.starts_with('0'))
                || raw == "-0"
            {
                return Err(ServiceError::internal("Tagged integer encoding invalid."));
            }
            let num: Number = serde_json::from_str(raw)
                .map_err(|_| ServiceError::internal("Tagged integer parse failed."))?;
            Ok(Value::Number(num))
        }
        "decimal" => {
            let raw = payload
                .as_str()
                .ok_or_else(|| ServiceError::internal("Tagged decimal payload invalid."))?;
            let float = raw
                .parse::<f64>()
                .ok()
                .filter(|v| v.is_finite() && raw.len() <= 64)
                .ok_or_else(|| ServiceError::internal("Tagged decimal encoding invalid."))?;
            let repr = float_repr(float);
            let num: Number = serde_json::from_str(&repr)
                .map_err(|_| ServiceError::internal("Tagged decimal parse failed."))?;
            Ok(Value::Number(num))
        }
        "sequence" | "tuple" => {
            let items = payload
                .as_array()
                .ok_or_else(|| ServiceError::internal("Tagged sequence payload invalid."))?;
            let decoded = items.iter().map(untag).collect::<ServiceResult<Vec<_>>>()?;
            Ok(Value::Array(decoded))
        }
        "mapping" => {
            let entries = payload
                .as_array()
                .ok_or_else(|| ServiceError::internal("Tagged mapping payload invalid."))?;
            let mut map = Map::with_capacity(entries.len());
            for entry in entries {
                let kv = entry
                    .as_array()
                    .filter(|items| items.len() == 2)
                    .ok_or_else(|| ServiceError::internal("Tagged mapping entry invalid."))?;
                let key = match untag(&kv[0])? {
                    Value::String(s) => s,
                    other => scalar_text(&other).ok_or_else(|| {
                        ServiceError::internal("Tagged mapping key must be a scalar.")
                    })?,
                };
                map.insert(key, untag(&kv[1])?);
            }
            Ok(Value::Object(map))
        }
        _ => Err(ServiceError::internal("Unknown tagged value tag.")),
    }
}

fn tag_expression(expression: &Value) -> ServiceResult<Value> {
    let obj = expression
        .as_object()
        .ok_or_else(|| ServiceError::internal("Expression must be an object."))?;
    let mut out = Map::with_capacity(obj.len());
    for (k, v) in obj {
        if k == "value" {
            out.insert(k.clone(), tagged(v)?);
        } else if k == "children" {
            let children = v
                .as_array()
                .ok_or_else(|| ServiceError::internal("Expression children must be an array."))?;
            let tagged_children = children
                .iter()
                .map(tag_expression)
                .collect::<ServiceResult<Vec<_>>>()?;
            out.insert(k.clone(), Value::Array(tagged_children));
        } else {
            out.insert(k.clone(), v.clone());
        }
    }
    Ok(Value::Object(out))
}

fn decode_expression(expression: &Value) -> ServiceResult<Value> {
    let obj = expression
        .as_object()
        .ok_or_else(|| ServiceError::internal("Expression must be an object."))?;
    let mut out = Map::with_capacity(obj.len());
    for (k, v) in obj {
        if k == "value" {
            out.insert(k.clone(), untag(v)?);
        } else if k == "children" {
            let children = v
                .as_array()
                .ok_or_else(|| ServiceError::internal("Expression children must be an array."))?;
            let decoded_children = children
                .iter()
                .map(decode_expression)
                .collect::<ServiceResult<Vec<_>>>()?;
            out.insert(k.clone(), Value::Array(decoded_children));
        } else {
            out.insert(k.clone(), v.clone());
        }
    }
    Ok(Value::Object(out))
}

fn decode_semantic_model(raw: &Value) -> ServiceResult<Value> {
    let mut model = raw
        .as_object()
        .cloned()
        .ok_or_else(|| ServiceError::internal("Source-semantic model must be an object."))?;
    if let Some(entities) = model.get_mut("entities").and_then(Value::as_array_mut) {
        for entity in entities {
            if let Some(fields) = entity.get_mut("fields").and_then(Value::as_array_mut) {
                for field in fields {
                    if let Some(expr) = field.get("expression").filter(|v| !v.is_null()) {
                        let decoded = decode_expression(expr)?;
                        if let Some(obj) = field.as_object_mut() {
                            obj.insert("expression".into(), decoded);
                        }
                    }
                }
            }
        }
    }
    if let Some(metrics) = model.get_mut("metrics").and_then(Value::as_array_mut) {
        for metric in metrics {
            if let Some(expr) = metric.get("expression") {
                let decoded = decode_expression(expr)?;
                if let Some(obj) = metric.as_object_mut() {
                    obj.insert("expression".into(), decoded);
                }
            }
        }
    }
    if let Some(parameters) = model.get_mut("parameters").and_then(Value::as_array_mut) {
        for param in parameters {
            if let Some(default_value) = param.get("default_value") {
                let decoded = untag(default_value)?;
                if let Some(obj) = param.as_object_mut() {
                    obj.insert("default_value".into(), decoded);
                }
            }
        }
    }
    Ok(Value::Object(model))
}

fn attrs_subset(node: &SourceNode, keys: &[&str]) -> ServiceResult<Value> {
    let mut map = Map::new();
    for key in keys {
        if let Some(value) = node.attributes.get(*key) {
            map.insert((*key).to_owned(), value.clone());
        }
    }
    tagged(&Value::Object(map))
}

fn attrs_map_subset(attrs: &Map<String, Value>, keys: &[&str]) -> ServiceResult<Value> {
    let mut map = Map::new();
    for key in keys {
        if let Some(value) = attrs.get(*key) {
            map.insert((*key).to_owned(), value.clone());
        }
    }
    tagged(&Value::Object(map))
}

fn starts_weeks_on_monday(datasource: &SourceNode) -> bool {
    datasource.children.iter().any(|node| {
        node.origin_tag == "date-options"
            && node.attributes.get("start-of-week").is_some_and(|day| {
                day.as_str()
                    .is_some_and(|day| day.eq_ignore_ascii_case("monday"))
            })
    })
}

fn attr_or_empty(attrs: &Map<String, Value>, key: &str) -> String {
    match attrs.get(key) {
        Some(value) if truthy(value) => scalar_text(value).unwrap_or_default(),
        _ => String::new(),
    }
}

fn name_start(parts: &[&str], level: usize) -> usize {
    let mut start = level - 1;
    while start > 1 && parts[start].starts_with(' ') {
        start -= 1;
    }
    start
}

fn logical_field_name(name: &str) -> String {
    let raw = strip(name);
    let tail = raw.rsplit_once("].[").map_or(raw, |(_, tail)| tail);
    let clean = tail.trim_matches(['[', ']']).trim_start_matches(':');
    let parts: Vec<&str> = clean.split(':').collect();
    for index in (1..parts.len()).rev() {
        if matches!(
            parts[index].to_lowercase().as_str(),
            "nk" | "ok" | "qk" | "uk"
        ) {
            return parts[name_start(&parts, index)..index].join(":");
        }
    }
    clean.to_owned()
}

fn raw_set_is_dynamic(raw: Option<&Map<String, Value>>) -> bool {
    let Some(root) = raw else {
        return false;
    };
    let mut stack = vec![root];
    while let Some(current) = stack.pop() {
        if let Some(attrib) = current.get("attrib").and_then(Value::as_object)
            && attrib
                .get("function")
                .and_then(Value::as_str)
                .is_some_and(|f| casefold(f) == "end")
        {
            return true;
        }
        if let Some(children) = current.get("children").and_then(Value::as_array) {
            for child in children {
                if let Some(map) = child.as_object() {
                    stack.push(map);
                }
            }
        }
    }
    false
}

fn raw_set_value(raw: &Value) -> Value {
    let Some(map) = raw.as_object() else {
        return Value::Null;
    };
    let function = map
        .get("attrib")
        .and_then(Value::as_object)
        .and_then(|attrib| attrib.get("function"))
        .and_then(scalar_text)
        .unwrap_or_default();
    let children = map
        .get("children")
        .and_then(Value::as_array)
        .map(|items| items.iter().map(raw_set_value).collect::<Vec<_>>())
        .unwrap_or_default();
    json!({
        "function": function,
        "children": children,
    })
}

fn nesting(expression: &Value) -> usize {
    let children = expression["children"].as_array().into_iter().flatten();
    children.map(|child| nesting(child) + 1).max().unwrap_or(0)
}

fn any_of(tests: &[Value]) -> Value {
    if let [only] = tests {
        return only.clone();
    }
    let (left, right) = tests.split_at(tests.len() / 2);
    json!({
        "kind": "binary",
        "value": Value::Null,
        "data_type": "boolean",
        "name": "",
        "entity": "",
        "op": "or",
        "distinct": false,
        "children": [any_of(left), any_of(right)],
    })
}

fn with_children(expression: &Value, children: Vec<Value>) -> Value {
    let mut out: Map<String, Value> = expression
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(key, _)| *key != "children")
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect();
    out.insert("children".into(), children.into());
    Value::Object(out)
}

fn first_match(choice: &Value, tests: &[Value], values: &[Value]) -> Value {
    if let [only] = values {
        return only.clone();
    }
    let (left, right) = tests.split_at(values.len() / 2);
    let (first, rest) = values.split_at(left.len());
    with_children(
        choice,
        vec![
            any_of(left),
            first_match(choice, left, first),
            first_match(choice, right, rest),
        ],
    )
}

fn halved(expression: &Value) -> Value {
    let mut tests = Vec::new();
    let mut values = Vec::new();
    let mut last = expression;
    while last["kind"] == "conditional"
        && let Some([test, value, other]) = last["children"].as_array().map(Vec::as_slice)
    {
        tests.push(halved(test));
        values.push(halved(value));
        last = other;
    }
    if tests.len() > 1 {
        values.push(halved(last));
        return first_match(expression, &tests, &values);
    }
    match expression["children"].as_array() {
        Some(children) => with_children(expression, children.iter().map(halved).collect()),
        None => expression.clone(),
    }
}

fn within_nesting(expression: &Value) -> Option<Value> {
    if nesting(expression) <= source_semantic::MAX_NESTING {
        return Some(expression.clone());
    }
    Some(halved(expression)).filter(|found| nesting(found) <= source_semantic::MAX_NESTING)
}

fn parse_formula(formula: &str, sources: &[&str]) -> Option<Value> {
    parse_localized_formula(formula, sources, "")
}

fn parse_localized_formula(formula: &str, sources: &[&str], locale: &str) -> Option<Value> {
    let mut req = json!({
        "protocol": tableau_formula::PROTOCOL,
        "locale": locale,
        "formula": formula,
    });
    if !sources.is_empty() {
        req["sources"] = json!(sources);
    }
    let bytes = serde_json::to_vec(&req).ok()?;
    let answer = tableau_formula::execute_bytes(&bytes);
    let mut reader = serde_json::Deserializer::from_slice(&answer);
    reader.disable_recursion_limit();
    let resp = Value::deserialize(&mut reader).ok()?;
    if resp.get("status").and_then(Value::as_str) == Some("ok") {
        resp.get("expression").and_then(within_nesting)
    } else {
        None
    }
}

fn parameter_default(value: Option<&Value>) -> Value {
    let text = match value {
        Some(v) if truthy(v) => scalar_text(v).unwrap_or_default(),
        _ => String::new(),
    };
    let trimmed = strip(&text);
    if trimmed.is_empty() {
        return Value::Null;
    }
    match parse_formula(trimmed, &[]) {
        Some(expr) if expr.get("kind").and_then(Value::as_str) == Some("literal") => {
            expr.get("value").cloned().unwrap_or(Value::Null)
        }
        _ => Value::String(trimmed.to_owned()),
    }
}

fn parameter_domains(ast: &SourceAst) -> HashMap<String, Value> {
    ast.root
        .walk()
        .into_iter()
        .filter(|node| {
            node.kind == "parameter" && !node.attributes.get("security_policy").is_some_and(truthy)
        })
        .filter_map(|node| {
            let mut domain = Map::new();
            if let Some(options) = node.attributes.get("options").and_then(Value::as_array) {
                let options: Vec<Value> = options
                    .iter()
                    .filter_map(|option| {
                        let value = parameter_default(option.get("value"));
                        let label = match option.get("label").and_then(Value::as_str) {
                            Some(label) if !label.is_empty() => label.to_owned(),
                            _ => scalar_text(&value)?,
                        };
                        (!value.is_null()).then(|| json!({"value": value, "label": label}))
                    })
                    .collect();
                domain.insert("options".into(), options.into());
            }
            if let Some(range) = node.attributes.get("range").and_then(Value::as_object) {
                let range: Map<String, Value> = range
                    .iter()
                    .map(|(key, value)| (key.clone(), parameter_default(Some(value))))
                    .filter(|(_, value)| !value.is_null())
                    .collect();
                domain.insert("range".into(), range.into());
            }
            (!domain.is_empty()).then(|| (logical_field_name(&node.name), domain.into()))
        })
        .collect()
}

fn allow_parameter_values(model: &mut Value, domains: &HashMap<String, Value>) {
    let parameters = model
        .get_mut("parameters")
        .and_then(Value::as_array_mut)
        .into_iter()
        .flatten();
    for parameter in parameters {
        let options = parameter["name"]
            .as_str()
            .and_then(|name| domains.get(name))
            .and_then(|domain| domain["options"].as_array());
        if let Some(options) = options {
            parameter["allowed_values"] = options
                .iter()
                .map(|option| option["value"].clone())
                .collect();
        }
    }
}

fn captions(ast: &SourceAst) -> HashMap<String, Option<String>> {
    let mut captions = HashMap::new();
    for node in ast.root.walk() {
        if !matches!(node.kind.as_str(), "field" | "calculation" | "parameter")
            || node.attributes.get("security_policy").is_some_and(truthy)
        {
            continue;
        }
        let caption = attr_or_empty(&node.attributes, "caption");
        let caption = strip(&caption);
        let name = logical_field_name(&node.name);
        if caption.is_empty() || caption == name {
            continue;
        }
        captions
            .entry(name)
            .and_modify(|known: &mut Option<String>| {
                if known.as_deref() != Some(caption) {
                    *known = None;
                }
            })
            .or_insert_with(|| Some(caption.to_owned()));
    }
    captions
}

fn describe_with_captions(model: &mut Value, captions: &HashMap<String, Option<String>>) {
    let describe = |items: Option<&mut Value>| {
        for item in items.and_then(Value::as_array_mut).into_iter().flatten() {
            let caption = item["name"]
                .as_str()
                .and_then(|name| captions.get(name)?.clone());
            if let Some(caption) = caption
                && item["description"] == ""
            {
                item["description"] = caption.into();
            }
        }
    };
    describe(model.get_mut("metrics"));
    describe(model.get_mut("parameters"));
    for entity in model
        .get_mut("entities")
        .and_then(Value::as_array_mut)
        .into_iter()
        .flatten()
    {
        describe(entity.get_mut("fields"));
    }
}

fn calculation_expression(
    node: &SourceNode,
    parsed: Option<Value>,
) -> ServiceResult<Option<Value>> {
    let mapping = node
        .attributes
        .get("group_mapping")
        .and_then(Value::as_object);
    let source = attr_or_empty(&node.attributes, "group_source");
    if !source.is_empty()
        && let Some(mapping) = mapping
    {
        return Ok(Some(json!({
            "kind": "lookup_map",
            "value": tagged(&Value::Object(mapping.clone()))?,
            "data_type": "unknown",
            "name": source,
            "entity": "",
            "op": "",
            "distinct": false,
            "children": [],
        })));
    }
    let Some(parsed) = parsed else {
        return Ok(None);
    };
    let mut expr = tag_expression(&parsed)?;
    if expr.get("kind").and_then(Value::as_str) == Some("window")
        && let Some(table_calc) = node.attributes.get("table_calc").and_then(Value::as_object)
        && let Some(obj) = expr.as_object_mut()
    {
        obj.insert("value".into(), tagged(&Value::Object(table_calc.clone()))?);
    }
    Ok(Some(expr))
}

fn build_semantic_request(ast: &SourceAst) -> ServiceResult<Value> {
    let mut index = 0usize;
    let mut datasources = Vec::new();
    let sources = blend::sources(ast);
    for ds in &ast.root.children {
        if ds.kind != "datasource" {
            continue;
        }
        let mut children = Vec::new();
        for child in &ds.children {
            if !matches!(child.kind.as_str(), "field" | "calculation" | "parameter") {
                continue;
            }
            let security = child.attributes.get("security_policy").is_some_and(truthy);
            if child.kind == "parameter" && security {
                continue;
            }
            if let Some(table_calc) = child
                .attributes
                .get("table_calc")
                .and_then(Value::as_object)
                && table_calc
                    .keys()
                    .any(|key| !matches!(key.as_str(), "ordering_type" | "order_fields"))
            {
                return Err(ServiceError::bad_request(
                    "Source-semantic window metadata key is unsupported.",
                ));
            }
            index += 1;
            let datatype = attr_or_empty(&child.attributes, "datatype");
            let role = attr_or_empty(&child.attributes, "role");
            let raw_agg = attr_or_empty(&child.attributes, "aggregation");
            let aggregation = if raw_agg.is_empty() {
                "sum".to_owned()
            } else {
                casefold(strip(&raw_agg))
            };
            let is_set = child.origin_tag == "set";
            let target = logical_field_name(&attr_or_empty(&child.attributes, "set_target"));
            let members = if is_set {
                tagged_tuple(child.attributes.get("default_members"))?
            } else {
                tagged(&Value::Null)?
            };
            let raw_set = if is_set {
                child.raw_payload.as_ref().map_or(Value::Null, |map| {
                    raw_set_value(&Value::Object(map.clone()))
                })
            } else {
                Value::Null
            };
            let default_value = if child.kind == "parameter" && !is_set {
                tagged(&parameter_default(child.attributes.get("value")))?
            } else {
                tagged(&Value::Null)?
            };
            let (supported, proof) = if child.kind == "calculation" {
                let formula = attr_or_empty(&child.attributes, "formula");
                let parsed = blend::parse(child, &ds.name, &sources);
                let expression = if formula.is_empty() || parsed.is_some() {
                    calculation_expression(child, parsed)?
                } else {
                    None
                };
                (expression.is_some(), expression.unwrap_or(Value::Null))
            } else {
                (true, Value::Null)
            };
            let format =
                render_plan::tableau_format(&attr_or_empty(&child.attributes, "default-format"));
            let mut item = json!({
                "index": index,
                "kind": child.kind,
                "name": child.name,
                "datatype": datatype,
                "role": role,
                "aggregation": aggregation,
                "is_set": is_set,
                "security": security,
                "target": target,
                "members": members,
                "raw_set": raw_set,
                "default": default_value,
                "supported": supported,
                "failed": false,
                "proof": proof,
            });
            if let Some(format) = format {
                item["format_string"] = format.into();
            }
            children.push(item);
        }
        datasources.push(json!({
            "name": ds.name,
            "children": children,
        }));
    }
    Ok(json!({
        "protocol": SOURCE_SEMANTIC_PROTOCOL,
        "name": if ast.root.name.is_empty() { "tableau_model" } else { &ast.root.name },
        "datasources": datasources,
    }))
}

fn preorder(root: &SourceNode) -> Vec<&SourceNode> {
    let mut ordered = Vec::new();
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        ordered.push(node);
        for child in node.children.iter().rev() {
            stack.push(child);
        }
    }
    ordered
}

fn datasource_for_reference(
    datasources: &[&SourceNode],
    worksheets: &[&SourceNode],
    raw_value: &str,
) -> String {
    let raw = strip(raw_value);
    if raw.is_empty() {
        return String::new();
    }
    if let Some(ds) = datasources.iter().find(|ds| ds.name == raw) {
        return ds.name.clone();
    }
    let caption_matches: Vec<&str> = datasources
        .iter()
        .filter(|ds| {
            ds.attributes
                .get("caption")
                .and_then(scalar_text)
                .is_some_and(|caption| strip(&caption) == raw)
        })
        .map(|ds| ds.name.as_str())
        .collect();
    if caption_matches.len() == 1 {
        return caption_matches[0].to_owned();
    }
    if let Some(ws) = worksheets.iter().find(|ws| ws.name == raw)
        && let Some(deps) = ws.attributes.get("datasources").and_then(Value::as_array)
    {
        let non_empty: Vec<String> = deps
            .iter()
            .filter_map(scalar_text)
            .filter(|s| !strip(s).is_empty() && s != "Parameters")
            .collect();
        if non_empty.len() == 1 {
            return non_empty[0].clone();
        }
    }
    let non_params: Vec<&str> = datasources
        .iter()
        .map(|ds| ds.name.as_str())
        .filter(|name| *name != "Parameters")
        .collect();
    if non_params.len() == 1 {
        non_params[0].to_owned()
    } else {
        String::new()
    }
}

fn dashboard_attributes(
    dashboard: &SourceNode,
    datasources: &[&SourceNode],
    worksheets: &[&SourceNode],
    set_targets: &HashMap<(String, String), String>,
) -> ServiceResult<Value> {
    if set_targets.is_empty() {
        return attrs_subset(dashboard, DASHBOARD_KEYS);
    }
    let mut controls = dashboard
        .attributes
        .get("controls")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    for zone in preorder(dashboard) {
        if zone.kind != "layout_zone" {
            continue;
        }
        let raw_type = attr_or_empty(&zone.attributes, "type-v2");
        let kind = if raw_type.is_empty() {
            attr_or_empty(&zone.attributes, "type")
        } else {
            raw_type
        };
        if kind.to_lowercase() != "setmembership" {
            continue;
        }
        let reference = attr_or_empty(&zone.attributes, "param");
        let owner = reference
            .rsplit_once("].[")
            .map_or("", |(prefix, _)| prefix.strip_prefix('[').unwrap_or(prefix));
        let name = logical_field_name(&reference);
        let datasource = datasource_for_reference(datasources, worksheets, owner);
        if let Some(target) = set_targets.get(&(datasource.clone(), name.clone())) {
            let title = zone
                .attributes
                .get("title")
                .filter(|v| truthy(v))
                .cloned()
                .unwrap_or_else(|| Value::String(name.clone()));
            controls.push(json!({
                "field": target,
                "set_parameter": name,
                "datasource": datasource,
                "title": title,
                "type": "setmembership",
                "layout": zone.attributes,
            }));
        }
    }
    let mut merged = dashboard.attributes.clone();
    merged.insert("controls".into(), Value::Array(controls));
    attrs_map_subset(&merged, DASHBOARD_KEYS)
}

fn unnamed_values(node: &SourceNode) -> ServiceResult<Vec<Value>> {
    for (key, value) in &node.attributes {
        if key.ends_with("}unnamed") {
            return Ok(vec![tagged(value)?]);
        }
    }
    Ok(Vec::new())
}

fn top_n_value(node: &SourceNode) -> ServiceResult<Value> {
    let Some(spec) = node.attributes.get("top_n").and_then(Value::as_object) else {
        return Ok(Value::Null);
    };
    let units = attr_or_empty(spec, "units").to_lowercase();
    if !matches!(units.as_str(), "" | "records") {
        return Ok(Value::Null);
    }
    let limit = match spec.get("count") {
        Some(Value::String(text)) => match strip(text).parse::<i128>() {
            Ok(v) if v > 0 => v,
            _ => return Ok(Value::Null),
        },
        Some(Value::Number(num)) => {
            let raw = num.to_string();
            let parsed = if raw.contains(['.', 'e', 'E']) {
                raw.parse::<f64>()
                    .ok()
                    .filter(|v| v.is_finite())
                    .map(|v| v as i128)
            } else {
                raw.parse::<i128>().ok()
            };
            match parsed {
                Some(v) if v > 0 => v,
                _ => return Ok(Value::Null),
            }
        }
        _ => return Ok(Value::Null),
    };
    let expr_text = attr_or_empty(spec, "expression");
    let expr_text = strip(&expr_text);
    if expr_text.is_empty() {
        return Ok(Value::Null);
    }
    let Some(parsed) = parse_formula(expr_text, &[]) else {
        return Ok(Value::Null);
    };
    let is_ascending = attr_or_empty(spec, "direction").to_lowercase() == "asc"
        || attr_or_empty(spec, "end").to_lowercase() == "bottom";
    let direction = if is_ascending { "asc" } else { "desc" };
    Ok(json!({
        "expression": tag_expression(&parsed)?,
        "direction": direction,
        "limit": limit.to_string(),
    }))
}

fn collect_set_names(expression: &Value, out: &mut Vec<Value>) {
    let mut stack = vec![expression];
    while let Some(node) = stack.pop() {
        if node.get("kind").and_then(Value::as_str) == Some("set_membership")
            && let Some(name) = node.get("name").and_then(Value::as_str)
        {
            out.push(Value::String(name.to_owned()));
        }
        if let Some(children) = node.get("children").and_then(Value::as_array) {
            for child in children.iter().rev() {
                stack.push(child);
            }
        }
    }
}

fn compact_model(semantic_model: &Value) -> Value {
    let mut metrics = Vec::new();
    let blended = blend::blended_metrics(semantic_model);
    if let Some(items) = semantic_model.get("metrics").and_then(Value::as_array) {
        for metric in items {
            let expression = metric.get("expression");
            let aggregation = match expression
                .and_then(|expr| expr.get("kind"))
                .and_then(Value::as_str)
            {
                Some("agg") => expression
                    .and_then(|expr| expr.get("name"))
                    .and_then(Value::as_str)
                    .unwrap_or(""),
                Some("lod") => expression
                    .and_then(|expr| expr.get("name"))
                    .and_then(Value::as_str)
                    .filter(|name| *name == "include")
                    .unwrap_or("lod"),
                _ => "",
            };
            let name = metric.get("name").and_then(Value::as_str).unwrap_or("");
            let aggregation = if blended.contains_key(name) {
                "blend"
            } else {
                aggregation
            };
            metrics.push(json!({
                "name": name,
                "aggregation": aggregation,
                "entity": metric.get("entity").and_then(Value::as_str).unwrap_or(""),
            }));
        }
    }
    let mut parameters = Vec::new();
    if let Some(items) = semantic_model.get("parameters").and_then(Value::as_array) {
        for param in items {
            let default_state = match param.get("default_value") {
                None | Some(Value::Null) => "none",
                Some(value) if truthy(value) => "filled",
                Some(_) => "empty",
            };
            parameters.push(json!({
                "name": param.get("name").and_then(Value::as_str).unwrap_or(""),
                "is_set": param.get("is_set").and_then(Value::as_bool).unwrap_or(false),
                "default": default_state,
            }));
        }
    }
    let mut fields = Vec::new();
    if let Some(entities) = semantic_model.get("entities").and_then(Value::as_array) {
        for entity in entities {
            if let Some(items) = entity.get("fields").and_then(Value::as_array) {
                for item in items {
                    let Some(expr) = item.get("expression").filter(|v| !v.is_null()) else {
                        continue;
                    };
                    let mut sets = Vec::new();
                    collect_set_names(expr, &mut sets);
                    fields.push(json!({
                        "name": item.get("name").and_then(Value::as_str).unwrap_or(""),
                        "sets": sets,
                    }));
                }
            }
        }
    }
    json!({
        "metrics": metrics,
        "parameters": parameters,
        "fields": fields,
    })
}

fn worksheet_mark(worksheet: &SourceNode) -> &str {
    let panes: Vec<&SourceNode> = worksheet
        .children
        .iter()
        .filter(|child| child.kind == "visual")
        .collect();
    [("rows", "y-axis-name"), ("columns", "x-axis-name")]
        .into_iter()
        .flat_map(|(shelf, axis)| {
            items(&worksheet.attributes, shelf)
                .iter()
                .filter_map(Value::as_str)
                .map(move |pill| (format!("[{pill}]"), axis))
        })
        .find_map(|(pill, axis)| {
            panes.iter().find(|pane| {
                pane.attributes
                    .get(axis)
                    .and_then(Value::as_str)
                    .is_some_and(|name| name.ends_with(&pill))
            })
        })
        .or_else(|| panes.first())
        .map_or("", |pane| pane.name.as_str())
}

fn items<'a>(attributes: &'a Map<String, Value>, key: &str) -> &'a [Value] {
    attributes
        .get(key)
        .and_then(Value::as_array)
        .map_or(&[], Vec::as_slice)
}

fn build_render_plan_request(ast: &SourceAst, semantic_model: &Value) -> ServiceResult<Value> {
    let today = chrono::Utc::now().date_naive().num_days_from_ce();
    let provenance = ast.provenance.as_ref();
    let ordered = preorder(&ast.root);
    let dashboards: Vec<&SourceNode> = ast
        .root
        .children
        .iter()
        .filter(|n| n.kind == "page" && n.origin_tag == "dashboard")
        .collect();
    let worksheets: Vec<&SourceNode> = ast
        .root
        .children
        .iter()
        .filter(|n| n.kind == "page" && n.origin_tag == "worksheet")
        .collect();
    let datasources: Vec<&SourceNode> = ast
        .root
        .children
        .iter()
        .filter(|n| n.kind == "datasource")
        .collect();
    let calculations: Vec<&SourceNode> = ordered
        .iter()
        .copied()
        .filter(|n| n.kind == "calculation")
        .collect();
    let parameters: Vec<&SourceNode> = ordered
        .iter()
        .copied()
        .filter(|n| n.kind == "parameter")
        .collect();
    let filters: Vec<&SourceNode> = ordered
        .iter()
        .copied()
        .filter(|n| n.kind == "filter")
        .collect();
    let actions: Vec<&SourceNode> = ordered
        .iter()
        .copied()
        .filter(|n| n.origin_tag == "action")
        .collect();
    let filter_index: HashMap<usize, usize> = filters
        .iter()
        .enumerate()
        .map(|(idx, node)| (*node as *const SourceNode as usize, idx))
        .collect();
    let mut set_targets: HashMap<(String, String), String> = HashMap::new();
    for ds in &datasources {
        for node in &ds.children {
            if node.origin_tag == "set"
                && !node.attributes.get("security_policy").is_some_and(truthy)
                && !raw_set_is_dynamic(node.raw_payload.as_ref())
            {
                let target = attr_or_empty(&node.attributes, "set_target");
                if !target.is_empty() {
                    set_targets.insert(
                        (ds.name.clone(), logical_field_name(&node.name)),
                        logical_field_name(&target),
                    );
                }
            }
        }
    }
    let mut dashboards_json = Vec::with_capacity(dashboards.len());
    for db in &dashboards {
        let mut zones = Vec::new();
        for zone in preorder(db) {
            if zone.kind == "layout_zone" {
                zones.push(json!({
                    "name": zone.name,
                    "attributes": attrs_subset(zone, ZONE_KEYS)?,
                }));
            }
        }
        dashboards_json.push(json!({
            "name": db.name,
            "attributes": dashboard_attributes(db, &datasources, &worksheets, &set_targets)?,
            "zones": zones,
        }));
    }
    let mut worksheets_json = Vec::with_capacity(worksheets.len());
    for ws in &worksheets {
        let mark = worksheet_mark(ws);
        let forecast = match ws.children.iter().find(|c| c.kind == "forecast") {
            Some(node) => attrs_subset(node, FORECAST_KEYS)?,
            None => Value::Null,
        };
        let ws_filters: Vec<usize> = ws
            .children
            .iter()
            .filter(|c| c.kind == "filter")
            .filter_map(|c| {
                filter_index
                    .get(&(c as *const SourceNode as usize))
                    .copied()
            })
            .collect();
        worksheets_json.push(json!({
            "name": ws.name,
            "attributes": attrs_subset(ws, WORKSHEET_KEYS)?,
            "mark": mark,
            "forecast": forecast,
            "filters": ws_filters,
        }));
    }
    let mut datasources_json = Vec::with_capacity(datasources.len());
    for ds in &datasources {
        let mut fields = Vec::new();
        for child in &ds.children {
            if matches!(child.kind.as_str(), "field" | "calculation") {
                fields.push(json!({
                    "name": child.name,
                    "attributes": attrs_subset(child, &["caption", "datatype", "default-format"])?,
                    "unnamed": unnamed_values(child)?,
                }));
            }
        }
        let mut attributes = ds.attributes.clone();
        if starts_weeks_on_monday(ds) {
            attributes.insert("week_start".into(), json!("monday"));
        }
        datasources_json.push(json!({
            "name": ds.name,
            "attributes": attrs_map_subset(&attributes, &["caption", "drill_paths", "week_start", "color_encodings"])?,
            "fields": fields,
        }));
    }
    let sources = blend::sources(ast);
    let owners: HashMap<*const SourceNode, &str> = datasources
        .iter()
        .flat_map(|ds| {
            ds.children
                .iter()
                .map(move |node| (std::ptr::from_ref(node), ds.name.as_str()))
        })
        .collect();
    let mut calculations_json = Vec::with_capacity(calculations.len());
    for node in &calculations {
        let owner = owners.get(&std::ptr::from_ref(*node)).copied();
        let mut attributes = node.attributes.clone();
        if let Some(owner) = owner {
            attributes.insert("owner".into(), json!(owner));
        }
        let grouped = node
            .attributes
            .get("group_mapping")
            .is_some_and(|v| !v.is_null());
        let classification = if grouped {
            Value::Null
        } else {
            let formula = attr_or_empty(&node.attributes, "formula");
            if formula.is_empty() {
                json!({
                    "supported": false,
                    "reason": "Empty Tableau calculation cannot be executed",
                })
            } else if blend::parse(node, owner.unwrap_or(""), &sources).is_some() {
                json!({
                    "supported": true,
                    "reason": "",
                })
            } else {
                json!({
                    "supported": false,
                    "reason": "calculated fields whose formula has no exact equivalent",
                })
            }
        };
        calculations_json.push(json!({
            "name": node.name,
            "attributes": attrs_map_subset(&attributes, &["formula", "datatype", "owner"])?,
            "grouped": grouped,
            "classification": classification,
        }));
    }
    let mut parameters_json = Vec::with_capacity(parameters.len());
    let domains = parameter_domains(ast);
    for node in &parameters {
        let mut attributes = node.attributes.clone();
        if let Some(domain) = domains.get(&logical_field_name(&node.name)) {
            let allowed: Vec<_> = domain["options"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|option| option["value"].clone())
                .collect();
            attributes.insert("allowed".into(), allowed.into());
            attributes.insert("is_range".into(), domain["range"].is_object().into());
        }
        parameters_json.push(json!({
            "name": node.name,
            "attributes": attrs_map_subset(
                &attributes,
                &["caption", "alias", "value", "allowed", "is_range"],
            )?,
            "secured": node.attributes.get("security_policy").is_some_and(truthy),
        }));
    }
    let mut filters_json = Vec::with_capacity(filters.len());
    for node in &filters {
        filters_json.push(json!({
            "name": node.name,
            "attributes": attrs_subset(node, FILTER_KEYS)?,
            "top_n": top_n_value(node)?,
        }));
    }
    let mut actions_json = Vec::with_capacity(actions.len());
    for node in &actions {
        let mut attributes = node.attributes.clone();
        let group = attr_or_empty(&attributes, "param_target_group");
        if let Some((owner, _)) = group.rsplit_once("].[") {
            let owner = owner.strip_prefix('[').unwrap_or(owner);
            let datasource = datasource_for_reference(&datasources, &worksheets, owner);
            if let Some(field) = set_targets.get(&(datasource, logical_field_name(&group))) {
                attributes.insert("set_field".into(), json!(field));
            }
        }
        actions_json.push(json!({
            "name": node.name,
            "attributes": attrs_map_subset(&attributes, ACTION_KEYS)?,
        }));
    }
    let mut request = json!({
        "protocol": render_plan::PROTOCOL,
        "origin": "tableau",
        "today": today,
        "source": {
            "schema_version": SOURCE_AST_SCHEMA_VERSION,
            "origin_kind": ast.origin_kind,
            "artifact_path": provenance.map_or("", |p| p.artifact_path.as_str()),
            "artifact_hash": provenance.map_or("", |p| p.artifact_hash.as_str()),
            "semantic_schema_version": SEMANTIC_SCHEMA_VERSION,
        },
        "model": compact_model(semantic_model),
        "dashboards": dashboards_json,
        "worksheets": worksheets_json,
        "datasources": datasources_json,
        "calculations": calculations_json,
        "parameters": parameters_json,
        "filters": filters_json,
        "actions": actions_json,
    });
    let styled = ["style", "palettes"];
    if styled
        .iter()
        .any(|key| ast.root.attributes.contains_key(*key))
    {
        request["workbook_style"] = attrs_subset(&ast.root, &styled)?;
    }
    Ok(request)
}

fn binding_expression(
    expression: Value,
    aggregation: Option<&str>,
    metrics: &HashMap<String, Value>,
) -> ServiceResult<Value> {
    let Some(agg) = aggregation else {
        return Ok(expression);
    };
    let kind = expression.get("kind").and_then(Value::as_str).unwrap_or("");
    if agg == "year" && kind == "field_ref" {
        return Ok(json!({
            "kind": "func",
            "value": Value::Null,
            "data_type": "unknown",
            "name": "year",
            "entity": "",
            "op": "",
            "distinct": false,
            "children": [expression],
        }));
    }
    if ALLOWED_AGG_FUNCS.contains(&agg) {
        if kind == "field_ref" {
            return Ok(json!({
                "kind": "agg",
                "value": Value::Null,
                "data_type": "unknown",
                "name": agg,
                "entity": "",
                "op": "",
                "distinct": false,
                "children": [expression],
            }));
        }
        if kind == "measure_ref" {
            let name = expression.get("name").and_then(Value::as_str).unwrap_or("");
            let metric = metrics
                .get(name)
                .ok_or_else(|| ServiceError::internal("Metric missing for binding aggregation."))?;
            let body = metric
                .get("expression")
                .ok_or_else(|| ServiceError::internal("Metric missing expression."))?;
            let body_kind = body.get("kind").and_then(Value::as_str).unwrap_or("");
            if body_kind == "agg"
                && body["children"]
                    .as_array()
                    .is_some_and(|children| children.len() == 1)
            {
                let mut replaced = body.clone();
                replaced["name"] = json!(agg);
                return Ok(replaced);
            }
            if body_kind == "lod" && body.get("name").and_then(Value::as_str) == Some("include") {
                return Ok(json!({
                    "kind": "agg",
                    "value": Value::Null,
                    "data_type": "unknown",
                    "name": agg,
                    "entity": "",
                    "op": "",
                    "distinct": false,
                    "children": [body.clone()],
                }));
            }
        }
    }
    Err(ServiceError::internal(
        "Binding aggregation requires an allowed aggregate over a field.",
    ))
}

fn decode_query(raw: &Value, metrics: &HashMap<String, Value>) -> ServiceResult<Value> {
    let from_datasource = raw
        .get("from_datasource")
        .and_then(Value::as_str)
        .ok_or_else(|| ServiceError::internal("Query missing from_datasource."))?;
    let mut select = Vec::new();
    for entry in raw
        .get("select")
        .and_then(Value::as_array)
        .ok_or_else(|| ServiceError::internal("Query missing select."))?
    {
        let expr = decode_expression(
            entry
                .get("expression")
                .ok_or_else(|| ServiceError::internal("Select item missing expression."))?,
        )?;
        let agg = entry.get("aggregation").and_then(Value::as_str);
        let alias = entry
            .get("alias")
            .and_then(Value::as_str)
            .ok_or_else(|| ServiceError::internal("Select item missing alias."))?;
        select.push(json!({
            "expression": binding_expression(expr, agg, metrics)?,
            "alias": alias,
        }));
    }
    let mut filters = Vec::new();
    for entry in raw
        .get("filters")
        .and_then(Value::as_array)
        .ok_or_else(|| ServiceError::internal("Query missing filters."))?
    {
        let op = entry
            .get("op")
            .and_then(Value::as_str)
            .ok_or_else(|| ServiceError::internal("Filter missing op."))?;
        let expr = decode_expression(
            entry
                .get("expression")
                .ok_or_else(|| ServiceError::internal("Filter missing expression."))?,
        )?;
        let values = entry
            .get("values")
            .and_then(Value::as_array)
            .ok_or_else(|| ServiceError::internal("Filter missing values."))?
            .iter()
            .map(untag)
            .collect::<ServiceResult<Vec<_>>>()?;
        let mut filter = json!({
            "op": op,
            "expression": expr,
            "values": values,
        });
        if entry.get("context") == Some(&Value::Bool(true)) {
            filter["context"] = json!(true);
        }
        filters.push(filter);
    }
    let group_by = raw
        .get("group_by")
        .and_then(Value::as_array)
        .ok_or_else(|| ServiceError::internal("Query missing group_by."))?
        .iter()
        .map(decode_expression)
        .collect::<ServiceResult<Vec<_>>>()?;
    let mut sort_by = Vec::new();
    for entry in raw
        .get("sort_by")
        .and_then(Value::as_array)
        .ok_or_else(|| ServiceError::internal("Query missing sort_by."))?
    {
        let expr = decode_expression(
            entry
                .get("expression")
                .ok_or_else(|| ServiceError::internal("SortKey missing expression."))?,
        )?;
        let direction = entry
            .get("direction")
            .and_then(Value::as_str)
            .ok_or_else(|| ServiceError::internal("SortKey missing direction."))?;
        sort_by.push(json!({
            "expression": expr,
            "direction": direction,
        }));
    }
    let limit = match raw.get("limit") {
        None | Some(Value::Null) => Value::Null,
        Some(Value::String(text)) => {
            let num: Number = serde_json::from_str(text)
                .map_err(|_| ServiceError::internal("Query limit invalid."))?;
            Value::Number(num)
        }
        _ => return Err(ServiceError::internal("Query limit invalid.")),
    };
    Ok(json!({
        "from_datasource": from_datasource,
        "select": select,
        "filters": filters,
        "group_by": group_by,
        "sort_by": sort_by,
        "limit": limit,
        "parameters": {},
        "selections": [],
    }))
}

fn default_theme() -> Value {
    json!({
        "font_family": "Segoe UI, sans-serif",
        "font_size_pt": 10.0,
        "primary_color": "#111827",
        "background_color": "#FFFFFF",
        "card_background_color": "#FFFFFF",
        "text_color": "#1F2937",
        "color_palette": ["#2563EB", "#10B981", "#F59E0B", "#EF4444", "#8B5CF6"],
        "border_color": "#E5E7EB",
        "border_width_px": 0.0,
        "border_radius_px": 0.0,
        "shadow_enabled": false,
    })
}

fn safe_properties(raw: &Value) -> Map<String, Value> {
    raw["properties"]
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(key, value)| scan_properties(&json!({ *key: value }), "Visual").is_ok())
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect()
}

fn styled_theme(raw: &Value) -> Value {
    let mut theme = default_theme();
    for (key, value) in raw["style"].as_object().into_iter().flatten() {
        theme[key] = value.clone();
    }
    theme
}

fn default_accessibility() -> Value {
    json!({
        "alt_text": "",
        "aria_label": "",
        "tab_index": 0,
        "screen_reader_summary": "",
        "high_contrast_aware": true,
    })
}

const DRAWN_KEYS: [(&str, &str); 5] = [
    ("circle_view", "horizontal"),
    ("circle_view", "connect_by"),
    ("combo", "second_axis"),
    ("slicer", "slicer_style"),
    ("slicer", "selection_mode"),
];

fn add_drawing(visual: &mut Value, raw: &Value) {
    if raw["kind"] == "map" && raw["map_style"] == "density" {
        visual["map_style"] = json!("density");
    }
    for (kind, key) in DRAWN_KEYS {
        if raw["kind"] == kind && !raw[key].is_null() {
            visual[key] = raw[key].clone();
        }
    }
    if raw["kind"] != "custom_visual" || raw["custom_spec"].is_null() {
        return;
    }
    match dataviz_custom_visual::parse_spec(&raw["custom_spec"]) {
        Ok(spec) => visual["custom_spec"] = spec.normalized,
        Err(_) => visual["kind"] = json!("table"),
    }
}

fn reconstruct_compilation(
    ast: &SourceAst,
    mut semantic_model: Value,
    response: &Value,
) -> ServiceResult<SourceAstCompilation> {
    let metrics_map: HashMap<String, Value> = semantic_model
        .get("metrics")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|m| {
                    m.get("name")
                        .and_then(Value::as_str)
                        .map(|name| (name.to_owned(), m.clone()))
                })
                .collect()
        })
        .unwrap_or_default();

    let capabilities = response
        .get("capabilities")
        .and_then(Value::as_array)
        .cloned()
        .ok_or_else(|| ServiceError::internal("Render-plan response missing capabilities."))?;
    let capability_report = json!({
        "schema_version": SEMANTIC_SCHEMA_VERSION,
        "source_schema_version": SOURCE_AST_SCHEMA_VERSION,
        "capabilities": capabilities,
    });

    let domains = parameter_domains(ast);
    let blended = blend::blended_metrics(&semantic_model);
    let raw_visuals = response
        .get("visuals")
        .and_then(Value::as_array)
        .ok_or_else(|| ServiceError::internal("Render-plan response missing visuals."))?;
    let mut visuals = Vec::with_capacity(raw_visuals.len());
    let mut visual_by_name: HashMap<String, Value> = HashMap::with_capacity(raw_visuals.len());
    for raw in raw_visuals {
        let name = raw
            .get("name")
            .and_then(Value::as_str)
            .ok_or_else(|| ServiceError::internal("Visual missing name."))?;
        let query = match raw.get("query") {
            None | Some(Value::Null) => Value::Null,
            Some(q) => decode_query(q, &metrics_map)?,
        };
        let blended_sources = blend::queried_blends(&query, &blended);
        let mut visual = json!({
            "name": name,
            "kind": raw.get("kind").cloned().unwrap_or(Value::Null),
            "data_roles": raw.get("data_roles").cloned().unwrap_or_else(|| json!({})),
            "page": raw.get("page").cloned().unwrap_or_else(|| json!("")),
            "title": raw.get("title").cloned().unwrap_or_else(|| json!("")),
            "geometry": raw.get("geometry").cloned().unwrap_or_else(|| json!({})),
            "query": query,
            "forecast": raw.get("forecast").cloned().unwrap_or(Value::Null),
        });
        add_drawing(&mut visual, raw);
        if let Some(obj) = visual.as_object_mut() {
            if !blended_sources.is_empty() {
                obj.insert("blended_sources".into(), json!(blended_sources));
            }
            for key in ["image", "shape", "properties"] {
                if let Some(value) = raw.get(key) {
                    obj.insert(key.into(), value.clone());
                }
            }
            if let Some(domain) = raw["data_roles"]["filter_target"]
                .as_str()
                .and_then(|reference| reference.strip_prefix("parameter:"))
                .and_then(|name| domains.get(name))
            {
                obj.insert("parameter_domain".into(), domain.clone());
            }
            if let Some(policy) = raw
                .get("liveness_policy")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            {
                obj.insert("liveness_policy".into(), Value::String(policy.to_owned()));
            }
            if let Some(fmt) = raw.get("format_string").filter(|v| !v.is_null()) {
                obj.insert("format_string".into(), fmt.clone());
            }
            for key in ["role_formats", "role_labels"] {
                if let Some(entries) = raw.get(key).filter(|value| value.is_object()) {
                    obj.insert(key.into(), entries.clone());
                }
            }
        }
        visual_by_name.insert(name.to_owned(), visual.clone());
        visuals.push(visual);
    }

    let raw_interactions = response
        .get("interactions")
        .and_then(Value::as_array)
        .ok_or_else(|| ServiceError::internal("Render-plan response missing interactions."))?;
    let mut interactions = Vec::with_capacity(raw_interactions.len());
    for raw in raw_interactions {
        let values = raw
            .get("values")
            .and_then(Value::as_array)
            .ok_or_else(|| ServiceError::internal("Interaction missing values."))?
            .iter()
            .map(untag)
            .collect::<ServiceResult<Vec<_>>>()?;
        interactions.push(json!({
            "name": raw.get("name").cloned().unwrap_or_else(|| json!("")),
            "source": raw.get("source").cloned().unwrap_or_else(|| json!("")),
            "target": raw.get("target").cloned().unwrap_or_else(|| json!("")),
            "kind": raw.get("kind").cloned().unwrap_or_else(|| json!("")),
            "data_role": raw.get("data_role").cloned().unwrap_or_else(|| json!("")),
            "values": values,
        }));
    }

    let raw_filters = response
        .get("filters")
        .and_then(Value::as_array)
        .ok_or_else(|| ServiceError::internal("Render-plan response missing filters."))?;
    let mut model_filters = Vec::with_capacity(raw_filters.len());
    for raw in raw_filters {
        let target = decode_expression(
            raw.get("target")
                .ok_or_else(|| ServiceError::internal("Filter missing target."))?,
        )?;
        let values = raw
            .get("values")
            .and_then(Value::as_array)
            .ok_or_else(|| ServiceError::internal("Filter missing values."))?
            .iter()
            .map(untag)
            .collect::<ServiceResult<Vec<_>>>()?;
        let mut filter = json!({
            "name": raw.get("name").cloned().unwrap_or_else(|| json!("")),
            "target": target,
            "operator": raw.get("operator").cloned().unwrap_or_else(|| json!("")),
            "values": values,
            "applies_to": raw.get("applies_to").cloned().unwrap_or_else(|| json!([])),
            "description": "",
            "viewer_hidden": false,
            "viewer_locked": false,
        });
        if raw.get("context") == Some(&Value::Bool(true)) {
            filter["context"] = json!(true);
        }
        model_filters.push(filter);
    }
    if let Some(model_obj) = semantic_model.as_object_mut() {
        model_obj.insert("filters".into(), Value::Array(model_filters));
    }

    let metadata = response
        .get("metadata")
        .cloned()
        .ok_or_else(|| ServiceError::internal("Render-plan response missing metadata."))?;
    let safe_metadata = response
        .get("safe_metadata")
        .cloned()
        .ok_or_else(|| ServiceError::internal("Render-plan response missing safe_metadata."))?;

    let mut body = json!({
        "schema_version": RENDER_PLAN_SCHEMA_VERSION,
        "visuals": visuals,
        "interactions": interactions,
        "description": RENDER_PLAN_DESCRIPTION,
    });
    declare_parameters(&mut body, &semantic_model);
    if metadata.as_object().is_some_and(|m| !m.is_empty())
        && let Some(body_obj) = body.as_object_mut()
    {
        body_obj.insert("metadata".into(), metadata);
    }

    let mut field_owners: HashMap<String, HashSet<String>> = HashMap::new();
    if let Some(entities) = semantic_model.get("entities").and_then(Value::as_array) {
        for entity in entities {
            let entity_name = entity.get("name").and_then(Value::as_str).unwrap_or("");
            if let Some(fields) = entity.get("fields").and_then(Value::as_array) {
                for field in fields {
                    if let Some(field_name) = field.get("name").and_then(Value::as_str) {
                        field_owners
                            .entry(field_name.to_owned())
                            .or_default()
                            .insert(entity_name.to_owned());
                    }
                }
            }
        }
    }

    let raw_presentation_pages = response
        .get("presentation_pages")
        .and_then(Value::as_array)
        .ok_or_else(|| {
            ServiceError::internal("Render-plan response missing presentation_pages.")
        })?;
    let mut presentation_pages = Vec::with_capacity(raw_presentation_pages.len());
    for raw_page in raw_presentation_pages {
        let raw_page_visuals = raw_page
            .get("visuals")
            .and_then(Value::as_array)
            .ok_or_else(|| ServiceError::internal("Presentation page missing visuals."))?;
        let mut page_visuals = Vec::with_capacity(raw_page_visuals.len());
        for raw_visual in raw_page_visuals {
            let visual_id = raw_visual
                .get("visual_id")
                .and_then(Value::as_str)
                .ok_or_else(|| ServiceError::internal("VisualPresentation missing visual_id."))?;
            let spec_query = visual_by_name
                .get(visual_id)
                .and_then(|spec| spec.get("query"))
                .filter(|q| q.is_object());
            let datasource = spec_query
                .and_then(|q| q.get("from_datasource"))
                .and_then(Value::as_str)
                .unwrap_or("");
            let mut sort_spec = spec_query.and_then(|q| {
                if !q.get("limit").is_some_and(Value::is_null) {
                    return None;
                }
                let first = q.get("sort_by")?.as_array()?.first()?;
                let name = first.get("expression")?.get("name")?.as_str()?;
                let dir = first.get("direction")?.as_str()?;
                Some((name, dir))
            });
            let data_roles = visual_by_name
                .get(visual_id)
                .and_then(|spec| spec.get("data_roles"))
                .and_then(Value::as_object);
            let raw_geom = raw_visual
                .get("geometry")
                .and_then(Value::as_object)
                .ok_or_else(|| ServiceError::internal("VisualPresentation missing geometry."))?;
            let geometry = json!({
                "x": raw_geom.get("x").cloned().unwrap_or_else(|| json!(0.0)),
                "y": raw_geom.get("y").cloned().unwrap_or_else(|| json!(0.0)),
                "width": raw_geom.get("width").cloned().unwrap_or_else(|| json!(0.0)),
                "height": raw_geom.get("height").cloned().unwrap_or_else(|| json!(0.0)),
                "z_index": raw_geom.get("z_index").cloned().unwrap_or_else(|| json!(0)),
                "layout_mode": raw_geom.get("layout_mode").cloned().unwrap_or_else(|| json!("tiled")),
                "padding": raw_geom.get("padding").cloned().unwrap_or_else(|| json!([0.0, 0.0, 0.0, 0.0])),
            });
            let raw_bindings = raw_visual
                .get("bindings")
                .and_then(Value::as_array)
                .ok_or_else(|| ServiceError::internal("VisualPresentation missing bindings."))?;
            let is_bound_field = |name: &str| {
                data_roles.is_some_and(|roles| {
                    roles
                        .values()
                        .filter_map(Value::as_str)
                        .any(|reference| reference.strip_prefix("field:") == Some(name))
                })
            };
            let mut bindings = Vec::with_capacity(raw_bindings.len());
            for raw_binding in raw_bindings {
                let mut field_name = raw_binding
                    .get("field_name")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned();
                let aggregation = raw_binding
                    .get("aggregation")
                    .cloned()
                    .unwrap_or(Value::Null);
                let mut sort_order = Value::Null;
                if let Some((sort_name, sort_dir)) = sort_spec
                    && sort_name == field_name
                    && aggregation.is_null()
                {
                    sort_order = Value::String(sort_dir.to_owned());
                    sort_spec = None;
                }
                if !datasource.is_empty()
                    && field_owners.get(&field_name).is_some_and(|owners| {
                        owners.contains(datasource)
                            && (owners.len() > 1 || metrics_map.contains_key(&field_name))
                    })
                    && is_bound_field(&field_name)
                {
                    field_name = format!("{datasource}.{field_name}");
                }
                bindings.push(json!({
                    "binding_id": raw_binding.get("binding_id").cloned().unwrap_or_else(|| json!("")),
                    "field_name": field_name,
                    "role": raw_binding.get("role").cloned().unwrap_or_else(|| json!("")),
                    "aggregation": aggregation,
                    "format_string": Value::Null,
                    "display_name": raw_binding.get("display_name").cloned().unwrap_or(Value::Null),
                    "sort_order": sort_order,
                }));
            }
            let mut properties = Value::Object(safe_properties(raw_visual));
            if let Some(image) = visual_by_name
                .get(visual_id)
                .and_then(|spec| spec.get("image"))
            {
                properties["image"] = image.clone();
            }
            if let Some(reason) = raw_visual.get("query_unavailable_reason") {
                properties["query_unavailable_reason"] = reason.clone();
            }
            let drawn = visual_by_name.get(visual_id).unwrap_or(&Value::Null);
            for (key, property) in [
                ("map_style", "map_style"),
                ("custom_spec", "custom_visual_spec"),
            ] {
                if let Some(value) = drawn.get(key) {
                    properties[property] = value.clone();
                }
            }
            for (_, key) in DRAWN_KEYS {
                if let Some(value) = drawn.get(key) {
                    properties["display_style"][key] = value.clone();
                }
            }
            let intent = if raw_visual["intent"] == "custom_visual" && drawn["kind"] == "table" {
                json!("table")
            } else {
                raw_visual
                    .get("intent")
                    .cloned()
                    .unwrap_or_else(|| json!(""))
            };
            page_visuals.push(json!({
                "visual_id": visual_id,
                "intent": intent,
                "title": raw_visual.get("title").cloned().unwrap_or_else(|| json!("")),
                "subtitle": "",
                "geometry": geometry,
                "bindings": bindings,
                "style": styled_theme(raw_visual),
                "accessibility": default_accessibility(),
                "is_visible": visual_by_name.get(visual_id).is_none_or(|spec| spec["geometry"]["visibility"] != "hidden"),
                "properties": properties,
            }));
        }
        presentation_pages.push(json!({
            "page_id": raw_page.get("page_id").cloned().unwrap_or_else(|| json!("")),
            "name": raw_page.get("name").cloned().unwrap_or_else(|| json!("")),
            "display_name": raw_page.get("display_name").cloned().unwrap_or_else(|| json!("")),
            "is_hidden": false,
            "width": 1280.0,
            "height": 720.0,
            "theme": default_theme(),
            "accessibility": default_accessibility(),
            "visuals": page_visuals,
            "properties": safe_properties(raw_page),
        }));
    }
    let presentation_ir = json!({
        "schema_version": PRESENTATION_SCHEMA_VERSION,
        "doc_id": ast.root.name,
        "title": ast.root.name,
        "theme": default_theme(),
        "pages": presentation_pages,
        "metadata": safe_metadata,
    });

    let raw_interaction_pages = response
        .get("interaction_pages")
        .and_then(Value::as_array)
        .ok_or_else(|| ServiceError::internal("Render-plan response missing interaction_pages."))?;
    let mut interaction_pages = Vec::with_capacity(raw_interaction_pages.len());
    for raw_page in raw_interaction_pages {
        let mut page_filters = Vec::new();
        for entry in raw_page
            .get("filters")
            .and_then(Value::as_array)
            .ok_or_else(|| ServiceError::internal("Interaction page missing filters."))?
        {
            let values = entry
                .get("values")
                .and_then(Value::as_array)
                .ok_or_else(|| ServiceError::internal("FilterCondition missing values."))?
                .iter()
                .map(untag)
                .collect::<ServiceResult<Vec<_>>>()?;
            page_filters.push(json!({
                "filter_id": entry.get("filter_id").cloned().unwrap_or_else(|| json!("")),
                "name": entry.get("name").cloned().unwrap_or_else(|| json!("")),
                "target_field": entry.get("target_field").cloned().unwrap_or_else(|| json!("")),
                "operator": entry.get("operator").cloned().unwrap_or_else(|| json!("")),
                "values": values,
                "scope": entry.get("scope").cloned().unwrap_or_else(|| json!("page")),
                "target_visual_ids": entry.get("target_visual_ids").cloned().unwrap_or_else(|| json!([])),
                "is_interactive_slicer": entry.get("is_interactive_slicer").cloned().unwrap_or_else(|| json!(false)),
            }));
        }
        let mut cross_filters = Vec::new();
        for entry in raw_page
            .get("cross_filters")
            .and_then(Value::as_array)
            .ok_or_else(|| ServiceError::internal("Interaction page missing cross_filters."))?
        {
            cross_filters.push(json!({
                "rule_id": entry.get("rule_id").cloned().unwrap_or_else(|| json!("")),
                "source_visual_id": entry.get("source_visual_id").cloned().unwrap_or_else(|| json!("")),
                "target_visual_ids": entry.get("target_visual_ids").cloned().unwrap_or_else(|| json!([])),
                "behavior": entry.get("behavior").cloned().unwrap_or_else(|| json!("filter")),
                "bidirectional": false,
            }));
        }
        let mut drills = Vec::new();
        for entry in raw_page
            .get("drills")
            .and_then(Value::as_array)
            .ok_or_else(|| ServiceError::internal("Interaction page missing drills."))?
        {
            drills.push(json!({
                "drill_id": entry.get("drill_id").cloned().unwrap_or_else(|| json!("")),
                "target_visual_id": entry.get("target_visual_id").cloned().unwrap_or_else(|| json!("")),
                "hierarchy_levels": entry.get("hierarchy_levels").cloned().unwrap_or_else(|| json!([])),
                "current_level_index": 0,
                "allow_drill_down": true,
                "allow_drill_up": true,
                "drill_through_page_id": Value::Null,
            }));
        }
        let navigations: Vec<Value> = raw_page
            .get("navigations")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .map(|entry| {
                json!({
                    "action_id": entry["action_id"],
                    "trigger_source_id": entry["trigger_source_id"],
                    "kind": "page_nav",
                    "target_page_id": entry["target_page_id"],
                    "target_url": Value::Null,
                    "parameters": {},
                })
            })
            .collect();
        interaction_pages.push(json!({
            "page_id": raw_page.get("page_id").cloned().unwrap_or_else(|| json!("")),
            "selections": [],
            "filters": page_filters,
            "cross_filters": cross_filters,
            "drills": drills,
            "tooltips": [],
            "navigations": navigations,
        }));
    }
    let interaction_ir = json!({
        "schema_version": INTERACTION_SCHEMA_VERSION,
        "doc_id": ast.root.name,
        "global_filters": [],
        "pages": interaction_pages,
        "metadata": safe_metadata,
    });

    Ok(SourceAstCompilation {
        semantic_model,
        capability_report,
        presentation_ir,
        interaction_ir,
        render_plan: body,
    })
}

#[async_trait]
impl SourceAstCompiler for Native {
    async fn compile_source_ast(
        &self,
        source_ast: &SourceAst,
    ) -> ServiceResult<SourceAstCompilation> {
        let ast = source_ast.clone();
        blocking(move || {
            let semantic_request = build_semantic_request(&ast)?;
            let semantic_response = invoke_explained(&semantic_request, source_semantic::execute)?;
            let raw_model = semantic_response
                .get("model")
                .ok_or_else(|| ServiceError::internal("Source-semantic returned no model."))?;
            let mut semantic_model = decode_semantic_model(raw_model)?;
            allow_parameter_values(&mut semantic_model, &parameter_domains(&ast));
            describe_with_captions(&mut semantic_model, &captions(&ast));
            blend::link_calculations(&ast, &mut semantic_model);
            let lowered = blend::lower_sheets(&ast, &mut semantic_model);
            let sheets = lowered.as_ref().unwrap_or(&ast);
            let render_request = build_render_plan_request(sheets, &semantic_model)?;
            let render_response = invoke_explained(&render_request, render_plan::execute)?;
            reconstruct_compilation(&ast, semantic_model, &render_response)
        })
        .await
    }
}

#[async_trait]
impl TableauDatasetMaterializer for Native {
    async fn materialize_tableau_datasets(
        &self,
        source_ast: &SourceAst,
        package: &TableauPackage,
        max_rows: usize,
        output_dir: &Path,
        row_filters: &RowFilters,
    ) -> ServiceResult<Datasets> {
        let ast: hydration::SourceAst = cache::convert_ast(source_ast)?;
        let pkg = hydration::TableauPackage {
            source_path: package.source_path.clone(),
            workbook_path: package.workbook_path.clone(),
            data_root: package.data_root.clone(),
            artifact_hash: package.artifact_hash.clone(),
        };
        let mut options = hydration::MaterializeOptions::new(output_dir);
        options.max_rows = max_rows;
        options.row_filters = row_filters.clone();
        options.hyperd_path = std::env::var_os("DATAVIZ_HYPERD_PATH").map(Into::into);
        let datasets = hydration::materialize_tableau_datasets_async(ast, pkg, options).await?;
        Ok(cache::from_hydration_datasets(datasets))
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::sync::Arc;

    use arrow_array::{
        ArrayRef, BooleanArray, Int64Array, RecordBatch, StringArray, TimestampMicrosecondArray,
    };
    use dataviz_service_core::Principal;
    use dataviz_service_migration::dataset::{DatasetColumn, Datasets, MaterializedDataset};
    use dataviz_service_migration::render_plan::derive_render_plan;
    use dataviz_service_migration::tableau_import::{import_package, open_tableau_package};
    use dataviz_service_query as q;

    use super::*;
    use crate::local_tables::LocalTables;

    const WORKBOOK: &str = "<workbook><datasources><datasource name='ds'>
          <column name='[Region]' datatype='string' role='dimension' type='nominal'/>
          <column name='[Sales]' datatype='real' role='measure' type='quantitative'/>
          <column name='[Double]' datatype='real' role='measure' type='quantitative'><calculation class='tableau' formula='[Sales] * 2'/></column>
        </datasource></datasources><worksheets>
          <worksheet name='Lowest'><table><view><datasource-dependencies datasource='ds'/>
            <filter class='quantitative' column='[ds].[none:Sales:qk]' included-values='in-range-or-null'><min>1</min><max>5</max></filter></view>
            <rows>[ds].[none:Region:nk]</rows><cols>[ds].[min:Sales:qk]</cols></table></worksheet>
          <worksheet name='Highest'><table><view><datasource-dependencies datasource='ds'/></view>
            <rows>[ds].[none:Region:nk]</rows><cols>[ds].[max:Double:qk]</cols></table></worksheet>
          <worksheet name='Listed'><table><view><datasource-dependencies datasource='ds'>
              <column-instance column='[Sales]' derivation='Sum' name='[sum:Sales:qk]' pivot='key' type='quantitative'/>
              <column-instance column='[Double]' derivation='Sum' name='[sum:Double:qk]' pivot='key' type='quantitative'/></datasource-dependencies></view>
            <panes><pane><mark class='Text'/><encodings><text column='[ds].[Multiple Values]'/></encodings></pane></panes>
            <rows>[ds].[none:Region:nk]</rows><cols>[ds].[:Measure Names]</cols></table></worksheet>
        </worksheets><dashboards><dashboard name='Main'><zones>
          <zone id='1' name='Lowest' type-v2='worksheet' x='0' y='0' w='50000' h='50000'/>
          <zone id='2' type-v2='dashboard-object' x='50000' y='0' w='10000' h='5000'><button action='tabdoc:goto-sheet window-id=&quot;{0A}&quot;'><button-visual-state><caption>See more</caption></button-visual-state></button></zone>
        </zones></dashboard></dashboards>
        <windows><window class='worksheet' name='Highest'><simple-id uuid='{0A}'/></window></windows></workbook>";

    const DRAWINGS: &str = "<workbook><datasources><datasource name='ds'>
            <column name='[Day]' datatype='date' role='dimension' type='ordinal'/>
            <column name='[City]' datatype='string' role='dimension' type='nominal' semantic-role='[City].[Name]'/>
            <column name='[Kind]' datatype='string' role='dimension' type='nominal'/>
            <column name='[Sales]' datatype='real' role='measure' type='quantitative'/>
            <column name='[Goal]' datatype='real' role='measure' type='quantitative'/>
            </datasource></datasources><worksheets>
            <worksheet name='Layers'><table><view><datasource-dependencies datasource='ds'>
            <column-instance column='[Day]' derivation='Month-Trunc' name='[tmn:Day:qk]' pivot='key' type='quantitative'/>
            <column-instance column='[City]' derivation='None' name='[none:City:nk]' pivot='key' type='nominal'/>
            <column-instance column='[Sales]' derivation='Sum' name='[sum:Sales:qk]' pivot='key' type='quantitative'/>
            <column-instance column='[Goal]' derivation='Sum' name='[sum:Goal:qk]' pivot='key' type='quantitative'/></datasource-dependencies></view>
            <style><style-rule element='axis'><encoding attr='space' class='0' field='[ds].[sum:Goal:qk]' field-type='quantitative' fold='true' scope='rows' type='space'/></style-rule></style>
            <panes><pane><mark class='Automatic'/></pane>
            <pane id='1' y-axis-name='[ds].[sum:Sales:qk]'><mark class='Area'/><encodings><color column='[ds].[none:City:nk]'/></encodings></pane>
            <pane id='2' y-axis-name='[ds].[sum:Goal:qk]'><mark class='Circle'/><encodings><color column='[ds].[none:City:nk]'/></encodings></pane></panes>
            <rows>([ds].[sum:Sales:qk] + [ds].[sum:Goal:qk])</rows><cols>[ds].[tmn:Day:qk]</cols></table></worksheet>
            <worksheet name='Joined'><table><view><datasource-dependencies datasource='ds'>
            <column-instance column='[City]' derivation='None' name='[none:City:nk]' pivot='key' type='nominal'/>
            <column-instance column='[Kind]' derivation='None' name='[none:Kind:nk]' pivot='key' type='nominal'/>
            <column-instance column='[Sales]' derivation='Sum' name='[sum:Sales:qk]' pivot='key' type='quantitative'/></datasource-dependencies></view>
            <style><style-rule element='axis'><encoding attr='space' class='0' field='[ds].[sum:Sales:qk]' field-type='quantitative' fold='true' scope='cols' type='space'/></style-rule></style>
            <panes><pane><mark class='Automatic'/></pane>
            <pane id='1' x-axis-name='[ds].[sum:Sales:qk]'><mark class='Circle'/><encodings><color column='[ds].[none:Kind:nk]'/></encodings></pane>
            <pane id='2' x-axis-name='[ds].[sum:Sales:qk]' x-index='1'><mark class='Line'/><encodings><path column='[ds].[none:Kind:nk]'/></encodings></pane></panes>
            <rows>[ds].[none:City:nk]</rows><cols>([ds].[sum:Sales:qk] + [ds].[sum:Sales:qk])</cols></table></worksheet>
            <worksheet name='Places'><table><view><datasource-dependencies datasource='ds'>
            <column-instance column='[City]' derivation='None' name='[none:City:nk]' pivot='key' type='nominal'/></datasource-dependencies></view>
            <panes><pane><mark class='Heatmap'/><encodings><lod column='[ds].[none:City:nk]'/></encodings></pane></panes>
            <rows>[ds].[Latitude (generated)]</rows><cols>[ds].[Longitude (generated)]</cols></table></worksheet>
            </worksheets><dashboards><dashboard name='Main'><zones>
            <zone id='1' name='Layers' type-v2='worksheet' x='0' y='0' w='50000' h='50000'/>
            <zone id='2' name='Places' type-v2='worksheet' x='50000' y='0' w='50000' h='50000'/>
            <zone id='3' name='Joined' type-v2='worksheet' x='0' y='50000' w='50000' h='50000'/>
            <zone id='4' type-v2='filter' mode='radiolist' param='[ds].[none:Kind:nk]' x='50000' y='50000' w='50000' h='50000'/>
            </zones></dashboard></dashboards></workbook>";

    #[tokio::test]
    async fn layered_sheets_and_density_maps_keep_their_drawing_in_the_stored_plan() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("book.twb");
        std::fs::write(&path, DRAWINGS).unwrap();
        let package = open_tableau_package(&path, None).unwrap();
        let ast = import_package(&package, folder.path()).unwrap();
        let output = Native.compile_source_ast(&ast).await.unwrap();
        let stored = derive_render_plan(
            &output.semantic_model,
            &output.presentation_ir,
            &output.interaction_ir,
        )
        .unwrap();
        let pages = output.presentation_ir["pages"].as_array().unwrap();
        let layered = pages
            .iter()
            .flat_map(|page| page["visuals"].as_array().unwrap())
            .find(|visual| visual["visual_id"] == "Main::Layers")
            .unwrap();
        assert_eq!(layered["intent"], "custom_visual");
        let spec = &layered["properties"]["custom_visual_spec"];
        assert_eq!(spec["layers"].as_array().unwrap().len(), 2);
        for plan in [&output.render_plan, &stored] {
            let layers = named(plan, "Main::Layers");
            assert_eq!(layers["kind"], "custom_visual");
            assert_eq!(layers["custom_spec"]["layers"].as_array().unwrap().len(), 2);
            assert_eq!(layers["data_roles"]["comparison_metric"], "measure:Goal");
            let places = named(plan, "Main::Places");
            assert_eq!(places["kind"], "map");
            assert_eq!(places["map_style"], "density");
            let joined = named(plan, "Main::Joined");
            assert_eq!(joined["kind"], "circle_view");
            assert_eq!(joined["horizontal"], true);
            assert_eq!(joined["connect_by"], "field:Kind");
            assert!(layers.get("horizontal").is_none());
            let listed = named(plan, "Main::control_0");
            assert_eq!(listed["kind"], "slicer");
            assert_eq!(listed["slicer_style"], "list");
            assert_eq!(listed["selection_mode"], "single");
        }
    }

    #[test]
    fn a_drawing_that_is_not_valid_becomes_a_table() {
        for (raw, expected) in [
            (
                json!({"kind": "custom_visual", "custom_spec": {"schema_version": "2.0.0", "layers": "x"}}),
                json!({"kind": "table"}),
            ),
            (
                json!({"kind": "map", "map_style": "satellite"}),
                json!({"kind": "map"}),
            ),
            (
                json!({"kind": "bar", "map_style": "density"}),
                json!({"kind": "bar"}),
            ),
            (
                json!({"kind": "map", "map_style": "density"}),
                json!({"kind": "map", "map_style": "density"}),
            ),
            (
                json!({"kind": "combo", "second_axis": {"show": true}, "horizontal": true}),
                json!({"kind": "combo", "second_axis": {"show": true}}),
            ),
        ] {
            let mut visual = json!({"kind": raw["kind"]});
            add_drawing(&mut visual, &raw);
            assert_eq!(visual, expected);
        }
    }

    fn named<'a>(plan: &'a Value, name: &str) -> &'a Value {
        plan["visuals"]
            .as_array()
            .unwrap()
            .iter()
            .find(|visual| visual["name"] == name)
            .unwrap_or_else(|| panic!("{name} is missing from {}", plan["visuals"]))
    }

    fn blended_workbook() -> String {
        let sheet = |name: &str, linked: &str, view: &str, rows: &str, columns: &str| {
            format!(
                "<worksheet name='{name}'><table><view>
                  <datasources><datasource name='Sales'/><datasource name='Targets'/></datasources>
                  <datasource-dependencies datasource='Targets'>{linked}
                    <column-instance column='[Goal]' derivation='Sum' name='[sum:Goal:qk]' type='quantitative'/>
                  </datasource-dependencies><datasource-dependencies datasource='Sales'/>{view}</view>
                  <rows>{rows}</rows><cols>{columns}</cols></table></worksheet>"
            )
        };
        let region = "<column-instance column='[Region]' derivation='None' name='[none:Region:nk]' type='nominal'/>";
        let kind = "<column-instance column='[Kind]' derivation='None' name='[none:Kind:nk]' type='nominal'/>";
        let filter = "<filter class='categorical' column='[Targets].[none:Kind:nk]' context='true'>
            <groupfilter function='member' level='[none:Kind:nk]' member='&quot;Base&quot;'/></filter>";
        let (by_region, by_product) = ("[Sales].[none:Region:nk]", "[Sales].[none:Product:nk]");
        let goal = "[Targets].[sum:Goal:qk]";
        let sheets = [
            sheet(
                "Blended",
                &format!("{region}{kind}"),
                filter,
                by_region,
                goal,
            ),
            sheet(
                "Mixed",
                region,
                "",
                by_region,
                "[Sales].[usr:Attainment:qk]",
            ),
            sheet("Unlinked", "", "", by_product, goal),
            sheet("Outside", region, "", by_product, goal),
            sheet(
                "Secondary",
                &format!("{region}{kind}"),
                "",
                "([Sales].[none:Region:nk] / [Targets].[none:Kind:nk])",
                goal,
            ),
        ]
        .concat();
        format!(
            "<workbook><datasources>
              <datasource name='Sales'>
                <column name='[Region]' datatype='string' role='dimension' type='nominal'/>
                <column name='[Product]' datatype='string' role='dimension' type='nominal'/>
                <column name='[Amount]' datatype='real' role='measure' type='quantitative'/>
                <column name='[Attainment]' datatype='real' role='measure' type='quantitative'>
                  <calculation class='tableau' formula='SUM([Amount]) / SUM([Targets].[Goal])'/></column></datasource>
              <datasource name='Targets'>
                <column name='[Region]' datatype='string' role='dimension' type='nominal'/>
                <column name='[Kind]' datatype='string' role='dimension' type='nominal'/>
                <column name='[Goal]' datatype='real' role='measure' type='quantitative'/></datasource>
            </datasources><worksheets>{sheets}</worksheets></workbook>"
        )
    }

    #[tokio::test]
    async fn blended_sheets_read_each_source_on_its_own() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("book.twb");
        std::fs::write(&path, blended_workbook()).unwrap();
        let package = open_tableau_package(&path, None).unwrap();
        let ast = import_package(&package, folder.path()).unwrap();
        let output = Native.compile_source_ast(&ast).await.unwrap();
        let metric = |name: &str| {
            output.semantic_model["metrics"]
                .as_array()
                .unwrap()
                .iter()
                .find(|metric| metric["name"] == name)
                .unwrap_or_else(|| panic!("{name} is missing"))
        };
        let shared = metric("Goal (Targets)");
        assert_eq!(shared["entity"], "Sales");
        assert_eq!(shared["description"], "Goal");
        let mixed = &metric("Attainment")["expression"]["children"][1];
        for blend in [&shared["expression"], mixed] {
            assert_eq!(blend["name"], "blend", "{blend}");
            assert_eq!(blend["entity"], "Targets");
            let children = blend["children"].as_array().unwrap();
            assert_eq!(children.len(), 2, "{blend}");
            assert_eq!(children[0]["kind"], "agg");
            for (side, owner) in ["Sales", "Targets"].into_iter().enumerate() {
                assert_eq!(children[1]["children"][side]["entity"], owner);
                assert_eq!(children[1]["children"][side]["name"], "Region");
            }
        }
        let stored = derive_render_plan(
            &output.semantic_model,
            &output.presentation_ir,
            &output.interaction_ir,
        )
        .unwrap();
        for plan in [&output.render_plan, &stored] {
            for name in ["Blended", "Mixed", "Unlinked"] {
                let visual = named(plan, name);
                assert_eq!(visual["query"]["from_datasource"], "Sales", "{visual}");
                assert_eq!(visual["blended_sources"], json!(["Targets"]));
                assert_eq!(visual["query"]["group_by"].as_array().unwrap().len(), 1);
            }
            let filter = &named(plan, "Blended")["query"]["filters"][0];
            assert_eq!(filter["expression"]["name"], "Kind");
            assert_eq!(filter["expression"]["entity"], "Targets");
            assert_eq!(filter["context"], true);
            for name in ["Outside", "Secondary"] {
                assert!(named(plan, name)["query"].is_null(), "{name}");
            }
        }
        let report = output.capability_report["capabilities"].to_string();
        assert!(report.contains("by a field that is not in the view"));
        assert!(report.contains("without adding it up"));
        assert!(!report.contains("has no exact equivalent"));
    }

    async fn compiled(workbook: &str) -> SourceAstCompilation {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("book.twb");
        std::fs::write(&path, workbook).unwrap();
        let package = open_tableau_package(&path, None).unwrap();
        let ast = import_package(&package, folder.path()).unwrap();
        Native.compile_source_ast(&ast).await.unwrap()
    }

    #[tokio::test]
    async fn a_calculation_without_a_formula_only_loses_itself() {
        let blank = "<column name='[Blank]' datatype='real' role='measure' type='quantitative'>
            <calculation class='tableau' formula=''/></column></datasource></datasources>";
        let output = compiled(&WORKBOOK.replace("</datasource></datasources>", blank)).await;
        let metrics = output.semantic_model["metrics"].as_array().unwrap();
        let names: Vec<_> = metrics.iter().map(|metric| &metric["name"]).collect();
        assert_eq!(names, ["Sales", "Double"]);
        let report = output.capability_report["capabilities"].to_string();
        assert!(report.contains("Empty Tableau calculation cannot be executed"));
        assert!(named(&output.render_plan, "Highest")["query"].is_object());
    }

    #[tokio::test]
    async fn blended_panes_follow_the_measure_that_replaces_their_pill() {
        let used = "<datasources><datasource name='Sales'/><datasource name='Targets'/></datasources>
            <datasource-dependencies datasource='Targets'>
            <column-instance column='[Region]' derivation='None' name='[none:Region:nk]' type='nominal'/>
            <column-instance column='[Goal]' derivation='Sum' name='[sum:Goal:qk]' type='quantitative'/>
            </datasource-dependencies><datasource-dependencies datasource='Sales'/>";
        let sheets = format!(
            "<worksheet name='Dual'><table><view>{used}</view>
             <style><style-rule element='axis'><encoding attr='space' class='0' field='[Sales].[sum:Amount:qk]' field-type='quantitative' fold='true' scope='rows' type='space'/></style-rule></style>
             <panes><pane><mark class='Automatic'/></pane>
             <pane id='1' y-axis-name='[Targets].[sum:Goal:qk]'><mark class='Line'/></pane>
             <pane id='2' y-axis-name='[Sales].[sum:Amount:qk]'><mark class='Bar'/></pane></panes>
             <rows>([Targets].[sum:Goal:qk] + [Sales].[sum:Amount:qk])</rows><cols>[Sales].[none:Region:nk]</cols></table></worksheet>
             <worksheet name='Bullet'><table><view>{used}</view>
             <panes><pane><mark class='Automatic'/><encodings><lod column='[Targets].[sum:Goal:qk]'/></encodings>
             <reference-line axis-column='[Sales].[sum:Amount:qk]' value-column='[Targets].[sum:Goal:qk]'/></pane></panes>
             <rows>[Sales].[none:Region:nk]</rows><cols>[Sales].[sum:Amount:qk]</cols></table></worksheet></worksheets>"
        );
        let amount = "<column name='[Amount]' datatype='real' role='measure' type='quantitative'/>";
        let own_goal = format!("{amount}{}", amount.replace("Amount", "Goal"));
        let workbook = blended_workbook()
            .replace("</worksheets>", &sheets)
            .replace(amount, &own_goal);
        let output = compiled(&workbook).await;
        let dual = named(&output.render_plan, "Dual");
        assert_eq!(dual["kind"], "combo", "{dual}");
        assert_eq!(dual["data_roles"]["y_axis"], "measure:Amount");
        assert_eq!(
            dual["data_roles"]["comparison_metric"],
            "measure:Goal (Targets)"
        );
        let bullet = named(&output.render_plan, "Bullet");
        assert_eq!(bullet["kind"], "bullet", "{bullet}");
        assert_eq!(bullet["data_roles"]["y_axis"], "measure:Amount");
        assert_eq!(
            bullet["data_roles"]["target_metric"],
            "measure:Goal (Targets)"
        );
    }

    #[test]
    fn blended_sheets_read_names_with_colons_whole() {
        for colon in [": ", ":"] {
            let workbook = blended_workbook()
                .replace("Region", &format!("Sales{colon}Region"))
                .replace("Goal", &format!("Goal{colon}Plan"))
                .replace("Attainment", &format!("Goal{colon}Attainment"));
            let by_region =
                format!("<rows>[Sales].[none:Sales{colon}Region:nk]</rows><cols>[Sales].[usr:Goal");
            assert!(workbook.contains(&by_region));
            let by_product = "<rows>[Sales].[none:Product:nk]</rows><cols>[Sales].[usr:Goal";
            let apart = workbook.replace(&by_region, by_product);
            for (workbook, expected) in [(&workbook, None), (&apart, Some("link"))] {
                let folder = tempfile::tempdir().unwrap();
                let path = folder.path().join("book.twb");
                std::fs::write(&path, workbook).unwrap();
                let package = open_tableau_package(&path, None).unwrap();
                let ast = import_package(&package, folder.path()).unwrap();
                let request = build_semantic_request(&ast).unwrap();
                let answer = invoke_explained(&request, source_semantic::execute).unwrap();
                let mut model = decode_semantic_model(&answer["model"]).unwrap();
                blend::link_calculations(&ast, &mut model);
                let lowered = blend::lower_sheets(&ast, &mut model).unwrap();
                let sheet = |name: &str| {
                    let page = |node: &&SourceNode| node.kind == "page" && node.name == name;
                    &lowered.root.children.iter().find(page).unwrap().attributes
                };
                let goal = format!("usr:Goal{}Plan (Targets):qk", colon.replace(':', " "));
                assert_eq!(sheet("Blended")["columns"], json!([goal]));
                assert_eq!(sheet("Blended").get("blend_unavailable"), None);
                assert_eq!(sheet("Mixed")["blended_sources"], json!(["Targets"]));
                let reason = sheet("Mixed").get("blend_unavailable");
                assert_eq!(reason.and_then(Value::as_str), expected);
            }
        }
        for (name, expected) in [
            ("[ds].[none:Goal: Plan:nk]", "Goal: Plan"),
            ("[Goal: Plan]", "Goal: Plan"),
            ("[ds].[pcto:sum:Sales:qk]", "Sales"),
        ] {
            assert_eq!(logical_field_name(name), expected);
        }
    }

    #[tokio::test]
    async fn top_filters_reach_the_stored_plan_only_when_they_count_members() {
        let view = "<datasource-dependencies datasource='ds'/></view>";
        for (units, is_applied) in [("records", true), ("percent", false)] {
            let filter = format!(
                "<datasource-dependencies datasource='ds'/>
                 <filter class='categorical' column='[ds].[none:Region:nk]'>
                 <groupfilter count='3' end='top' function='end' units='{units}'>
                 <groupfilter direction='DESC' expression='SUM([Sales])' function='order'>
                 <groupfilter function='level-members' level='[none:Region:nk]'/>
                 </groupfilter></groupfilter></filter></view>"
            );
            let output = compiled(&WORKBOOK.replace(view, &filter)).await;
            let stored = derive_render_plan(
                &output.semantic_model,
                &output.presentation_ir,
                &output.interaction_ir,
            )
            .unwrap();
            for plan in [&output.render_plan, &stored] {
                let filters = named(plan, "Highest")["query"]["filters"].to_string();
                assert_eq!(filters.contains("rank_desc"), is_applied, "{filters}");
            }
            let report = output.capability_report["capabilities"].to_string();
            let is_reported = report.contains("cannot be ranked exactly");
            assert_eq!(is_reported, !is_applied, "{report}");
        }
    }

    #[tokio::test]
    async fn relative_weeks_follow_the_first_day_of_the_datasource() {
        let view = "<datasource-dependencies datasource='ds'/></view>";
        let filter = "<datasource-dependencies datasource='ds'/>
            <filter class='relative-date' column='[ds].[none:Day:qk]' first-period='0'
              last-period='0' period-type='week'/></view>";
        for (options, unit) in [
            ("", "calendar_week"),
            (
                "<date-options start-of-week='monday'/>",
                "calendar_week_monday",
            ),
        ] {
            let day = format!(
                "{options}<column name='[Day]' datatype='date' role='dimension' type='ordinal'/>
                 </datasource></datasources>"
            );
            let workbook = WORKBOOK
                .replace(view, filter)
                .replace("</datasource></datasources>", &day);
            let output = compiled(&workbook).await;
            let stored = derive_render_plan(
                &output.semantic_model,
                &output.presentation_ir,
                &output.interaction_ir,
            )
            .unwrap();
            for plan in [&output.render_plan, &stored] {
                let filters = named(plan, "Highest")["query"]["filters"]
                    .as_array()
                    .unwrap();
                assert_eq!(filters.len(), 1);
                assert_eq!(filters[0]["op"], "relative_date");
                assert_eq!(filters[0]["values"], json!(["periods", 0, unit, 0]));
            }
        }
    }

    #[test]
    fn long_choices_are_halved_until_they_fit() {
        let formula = |count: usize| {
            let arms: Vec<String> = (0..count)
                .map(|n| format!("IF [Pick] = {n} THEN [Value {n}]"))
                .collect();
            format!("{} ELSE 0 END", arms.join(" ELSE"))
        };
        let short = parse_formula(&formula(3), &[]).unwrap();
        assert_eq!(nesting(&short), 4);
        let long = parse_formula(&formula(200), &[]).unwrap();
        assert!(nesting(&long) <= source_semantic::MAX_NESTING);
        fn chosen(expression: &Value, pick: i64) -> Value {
            let children = &expression["children"];
            match expression["kind"].as_str().unwrap() {
                "conditional" if chosen(&children[0], pick) == true => chosen(&children[1], pick),
                "conditional" => chosen(&children[2], pick),
                "binary" if expression["op"] == "or" => {
                    json!(chosen(&children[0], pick) == true || chosen(&children[1], pick) == true)
                }
                "binary" if expression["op"] == "and" => chosen(&children[1], pick),
                "binary" => json!(children[1]["value"] == pick),
                "field_ref" => expression["name"].clone(),
                _ => expression["value"].clone(),
            }
        }
        for pick in [0, 1, 99, 100, 199] {
            assert_eq!(chosen(&long, pick), format!("Value {pick}"));
        }
        assert_eq!(chosen(&long, 200), 0);
    }

    fn stored_table(
        folder: &std::path::Path,
        name: &str,
        columns: Vec<(&str, &str, ArrayRef)>,
    ) -> (Datasets, LocalTables) {
        let parquet_path = folder.join("table.parquet");
        let schema = columns.iter().map(|(name, data_type, _)| DatasetColumn {
            name: (*name).into(),
            data_type: (*data_type).into(),
            nullable: true,
        });
        let schema = schema.collect();
        let batch = RecordBatch::try_from_iter_with_nullable(
            columns
                .into_iter()
                .map(|(name, _, values)| (name, values, true)),
        )
        .unwrap();
        let file = std::fs::File::create(&parquet_path).unwrap();
        let mut writer = parquet::arrow::ArrowWriter::try_new(file, batch.schema(), None).unwrap();
        writer.write(&batch).unwrap();
        writer.close().unwrap();
        let sources = Datasets::from([(
            name.to_owned(),
            MaterializedDataset {
                name: name.into(),
                parquet_path,
                schema,
                row_count: batch.num_rows() as _,
                aliases: Default::default(),
                omitted_columns: Vec::new(),
            },
        )]);
        let executor =
            q::DuckDBQueryExecutor::new(q::DuckDBLimits::default(), folder.join("queries"));
        let options = q::SnapshotOptions {
            staging_directory: folder.join("staging"),
            ..Default::default()
        };
        let tables = LocalTables::new(Arc::new(executor.unwrap()), options).unwrap();
        (sources, tables)
    }

    #[tokio::test]
    async fn clock_parts_group_across_dates() {
        let folder = tempfile::tempdir().unwrap();
        let stamps = [
            "2025-01-01T08:07:59",
            "2025-01-02T08:12:03",
            "2025-01-03T19:07:03",
        ]
        .map(|stamp| {
            let stamp: chrono::NaiveDateTime = stamp.parse().unwrap();
            stamp.and_utc().timestamp_micros()
        });
        let (sources, tables) = stored_table(
            folder.path(),
            "ds",
            vec![
                (
                    "Stamp",
                    "timestamp",
                    Arc::new(TimestampMicrosecondArray::from(stamps.to_vec())),
                ),
                ("Sales", "int64", Arc::new(Int64Array::from(vec![2, 3, 6]))),
            ],
        );
        let sheets = [("hr", "hour"), ("mi", "minute"), ("sc", "second")].map(|(prefix, part)| {
            format!(
                "<worksheet name='{part}'><table>
                <view><datasource-dependencies datasource='ds'/></view>
                <rows>[ds].[{prefix}:Stamp:ok]</rows><cols>[ds].[sum:Sales:qk]</cols>
                </table></worksheet>"
            )
        });
        let output = compiled(&format!(
            "<workbook><datasources><datasource name='ds'>
            <column name='[Stamp]' datatype='datetime' role='dimension' type='ordinal'/>
            <column name='[Sales]' datatype='integer' role='measure' type='quantitative'/>
            </datasource></datasources><worksheets>{}</worksheets></workbook>",
            sheets.concat()
        ))
        .await;
        for (part, expected) in [
            ("hour", [(8, 5), (19, 6)]),
            ("minute", [(7, 8), (12, 3)]),
            ("second", [(3, 9), (59, 2)]),
        ] {
            let query = &named(&output.render_plan, part)["query"];
            let answer = tables
                .query(&output.semantic_model, &sources, query)
                .await
                .unwrap()
                .encode()
                .unwrap();
            let clock = format!("Stamp ({part})");
            let found: BTreeSet<_> = answer["rows"]
                .as_array()
                .unwrap()
                .iter()
                .map(|row| {
                    (
                        row[&clock].as_i64().unwrap(),
                        row["Sales"].as_i64().unwrap(),
                    )
                })
                .collect();
            assert_eq!(found, BTreeSet::from(expected), "{part}");
        }
    }

    #[tokio::test]
    async fn conditions_on_empty_cells_agree_in_both_engines() {
        let folder = tempfile::tempdir().unwrap();
        let (sources, tables) = stored_table(
            folder.path(),
            "table",
            vec![
                ("n", "int64", Arc::new(Int64Array::from(vec![1, 2, 3]))),
                (
                    "region",
                    "string",
                    Arc::new(StringArray::from(vec![None, Some("East"), Some("West")])),
                ),
                (
                    "score",
                    "int64",
                    Arc::new(Int64Array::from(vec![None, Some(1), Some(9)])),
                ),
                (
                    "paid",
                    "boolean",
                    Arc::new(BooleanArray::from(vec![None, Some(true), Some(false)])),
                ),
            ],
        );
        let semantic = json!({"entities": [{"name": "table", "fields": [
            {"name": "n"}, {"name": "region"}, {"name": "score"}, {"name": "paid"}]}]});
        let model: q::SemanticModel = serde_json::from_value(semantic.clone()).unwrap();
        let rows = q::decode_dataset(
            &json!({"columns": ["n", "region", "score", "paid"], "rows": [
                {"n": 1, "region": null, "score": null, "paid": null},
                {"n": 2, "region": "East", "score": 1, "paid": true},
                {"n": 3, "region": "West", "score": 9, "paid": false}]}),
            "table",
        )
        .unwrap();
        let reader = Principal {
            id: "reader".into(),
            tenant_id: "tenant".into(),
            issuer: "local".into(),
            audiences: Default::default(),
            scopes: Default::default(),
            roles: Default::default(),
            email: None,
            expires_at: chrono::Utc::now() + chrono::TimeDelta::hours(1),
        };
        for (formula, expected) in [
            ("IF [region] <> 'East' THEN 1 ELSE 0 END", json!([0, 0, 1])),
            ("IF NOT ([score] > 5) THEN 1 ELSE 0 END", json!([0, 1, 0])),
            ("IF [score] < 5 THEN 1 ELSE 0 END", json!([0, 1, 0])),
            ("IF [score] = NULL THEN 1 ELSE 0 END", json!([0, 0, 0])),
            ("IF [region] = [region] THEN 1 ELSE 0 END", json!([0, 1, 1])),
            (
                "CASE [region] WHEN NULL THEN 1 WHEN 'East' THEN 2 ELSE 3 END",
                json!([3, 2, 3]),
            ),
            (
                "NOT [region] IN ('East', 'North')",
                json!([null, false, true]),
            ),
            ("[region] <> 'East'", json!([null, false, true])),
            (
                "ISNULL([region]) OR [region] <> 'East'",
                json!([true, false, true]),
            ),
            (
                "IFNULL([region] = 'East', FALSE)",
                json!([false, true, false]),
            ),
            (
                "IIF([score] > 5 AND [region] = 'West', 'a', 'b')",
                json!([null, "b", "a"]),
            ),
            (
                "IIF([score] > 5 AND [region] = 'West', 'a', 'b', 'c')",
                json!(["c", "b", "a"]),
            ),
            (
                "IIF([score] > 5 OR NOT [paid], 'a', 'b', 'c')",
                json!(["c", "b", "a"]),
            ),
        ] {
            let number = json!({"kind": "field_ref", "name": "n"});
            let query = json!({
                "from_datasource": "table",
                "select": [
                    {"expression": number},
                    {"expression": parse_formula(formula, &[]).unwrap(), "alias": "found"}
                ],
                "sort_by": [{"expression": number, "direction": "asc"}],
            });
            let stored = tables.query(&semantic, &sources, &query).await.unwrap();
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            let spec: q::QuerySpec = serde_json::from_value(query).unwrap();
            let direct = q::execute_in_memory(&spec, &model, &rows, &reader, 10, deadline).unwrap();
            for (engine, answer) in [("snapshot", stored), ("memory", direct)] {
                let answer = answer.encode().unwrap();
                let found: Vec<Value> = answer["rows"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|row| row["found"].clone())
                    .collect();
                assert_eq!(json!(found), expected, "{engine}: {formula}");
            }
        }
    }

    const TARGET_REGION: &str = "<datasource name='Targets'>
                <column name='[Region]' datatype='string' role='dimension' type='nominal'/>";

    #[tokio::test]
    async fn blended_sheets_link_columns_the_workbook_only_lists_and_follow_aliases() {
        let workbook = blended_workbook()
            .replace(
                TARGET_REGION,
                "<datasource name='Targets'><connection><metadata-records>
                <metadata-record class='column'><local-name>[Region]</local-name><local-type>string</local-type></metadata-record></metadata-records></connection>",
            )
            .replacen(
                "<column name='[Region]' datatype='string' role='dimension' type='nominal'/>",
                "<column name='[Region]' datatype='string' role='dimension' type='nominal'><aliases>
                <alias key='&quot;Intensive&quot;' value='ICU'/></aliases></column>",
                1,
            );
        let output = compiled(&workbook).await;
        let metrics = output.semantic_model["metrics"].as_array().unwrap();
        let goal = metrics
            .iter()
            .find(|metric| metric["name"] == "Goal (Targets)")
            .unwrap();
        let link = &goal["expression"]["children"][1]["children"];
        assert_eq!(link[0]["name"], "Region");
        let hidden = &link[1];
        assert_eq!(hidden["kind"], "conditional");
        assert_eq!(hidden["children"][0]["children"][1]["value"], "ICU");
        assert_eq!(hidden["children"][1]["value"], "Intensive");
        let raw = &hidden["children"][2];
        assert_eq!(raw["children"][0]["children"][1]["value"], "Intensive");
        assert!(raw["children"][1]["value"].is_null());
        assert_eq!(raw["children"][2]["name"], "Region");
        assert!(!named(&output.render_plan, "Blended")["query"].is_null());
    }

    #[tokio::test]
    async fn blended_sheets_without_a_common_field_are_refused() {
        let workbook = blended_workbook().replace(TARGET_REGION, "<datasource name='Targets'>");
        let output = compiled(&workbook).await;
        for name in ["Mixed", "Unlinked"] {
            assert!(
                named(&output.render_plan, name)["query"].is_null(),
                "{name}"
            );
        }
        let report = output.capability_report["capabilities"].to_string();
        assert!(report.contains("share no usable field"), "{report}");
    }

    #[test]
    fn a_sheet_with_parameters_still_names_its_source() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("book.twb");
        std::fs::write(&path, WORKBOOK).unwrap();
        let package = open_tableau_package(&path, None).unwrap();
        let ast = import_package(&package, folder.path()).unwrap();
        let find = |name: &str| ast.root.children.iter().find(|node| node.name == name);
        let mut sheet = find("Lowest").unwrap().clone();
        sheet
            .attributes
            .insert("datasources".into(), json!(["ds", "Parameters"]));
        let source = find("ds").unwrap();
        let mut other = source.clone();
        other.name = "other".into();
        let owner = datasource_for_reference(&[source, &other], &[&sheet], "Lowest");
        assert_eq!(owner, "ds");
    }

    #[test]
    fn year_and_include_keep_their_input_expressions() {
        let field = json!({"kind":"field_ref","name":"Day"});
        let body = json!({"kind":"lod","name":"include","children":[field]});
        let metrics = HashMap::from([("Value".into(), json!({"expression":body}))]);
        let year = binding_expression(field.clone(), Some("year"), &metrics).unwrap();
        assert_eq!(year["kind"], "func");
        assert_eq!(year["name"], "year");
        assert_eq!(year["children"], json!([field]));
        let measure = json!({"kind":"measure_ref","name":"Value"});
        let total = binding_expression(measure, Some("sum"), &metrics).unwrap();
        assert_eq!(total["kind"], "agg");
        assert_eq!(total["name"], "sum");
        assert_eq!(total["children"], json!([body]));
    }

    #[test]
    fn membership_zones_add_a_control_for_the_set_target() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("book.twb");
        let xml = WORKBOOK.replace(
            "</zones>",
            "<zone id='3' type-v2='setmembership' param='[ds].[Chosen]'/></zones>",
        );
        std::fs::write(&path, xml).unwrap();
        let package = open_tableau_package(&path, None).unwrap();
        let ast = import_package(&package, folder.path()).unwrap();
        let find = |name: &str| {
            ast.root
                .children
                .iter()
                .find(|node| node.name == name)
                .unwrap()
        };
        let targets = HashMap::from([(("ds".into(), "Chosen".into()), "Region".into())]);
        let attrs = dashboard_attributes(find("Main"), &[find("ds")], &[], &targets).unwrap();
        let plain = untag(&attrs).unwrap();
        assert!(
            plain["controls"]
                .as_array()
                .unwrap()
                .iter()
                .any(|control| control["field"] == "Region"
                    && control["set_parameter"] == "Chosen"
                    && control["datasource"] == "ds")
        );
    }

    #[test]
    fn calculations_name_the_source_that_owns_them() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("book.twb");
        std::fs::write(&path, WORKBOOK).unwrap();
        let package = open_tableau_package(&path, None).unwrap();
        let ast = import_package(&package, folder.path()).unwrap();
        let request = build_render_plan_request(&ast, &json!({})).unwrap();
        let attributes = request["calculations"][0]["attributes"][1]
            .as_array()
            .unwrap();
        assert!(attributes.contains(&json!([["string", "owner"], ["string", "ds"]])));
    }

    #[tokio::test]
    async fn measures_keep_their_default_format_in_the_stored_model() {
        let workbook = WORKBOOK
            .replace(
                "<column name='[Sales]'",
                "<column default-format='c&quot;$&quot;#,##0' name='[Sales]'",
            )
            .replace(
                "<column name='[Double]'",
                "<column default-format='*00000' name='[Double]'",
            );
        let output = compiled(&workbook).await;
        let formats: Vec<_> = output.semantic_model["metrics"]
            .as_array()
            .unwrap()
            .iter()
            .map(|metric| (metric["name"].as_str(), metric["format_string"].as_str()))
            .collect();
        assert_eq!(
            formats,
            [
                (Some("Sales"), Some("\"$\"#,##0")),
                (Some("Double"), Some(""))
            ]
        );
    }

    #[tokio::test]
    async fn sheets_keep_their_numbers_and_buttons_in_the_stored_plan() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("book.twb");
        std::fs::write(&path, WORKBOOK).unwrap();
        let package = open_tableau_package(&path, None).unwrap();
        let ast = import_package(&package, folder.path()).unwrap();
        let output = Native.compile_source_ast(&ast).await.unwrap();
        let stored = derive_render_plan(
            &output.semantic_model,
            &output.presentation_ir,
            &output.interaction_ir,
        )
        .unwrap();
        let measures = |name: &str| -> Vec<Value> {
            let visual = named(&stored, name);
            visual["query"]["select"]
                .as_array()
                .unwrap_or_else(|| panic!("{visual} has no query: {}", stored["metadata"]))
                .iter()
                .map(|item| item["expression"].clone())
                .filter(|expression| expression["kind"] != "field_ref")
                .collect()
        };
        let lowest = measures("Main::Lowest");
        assert_eq!(lowest.len(), 1);
        assert_eq!(lowest[0]["name"], "min");
        let highest = measures("Highest");
        assert_eq!(highest.len(), 1);
        assert_eq!(highest[0]["name"], "max");
        assert!(highest[0].to_string().contains("\"value\":2"));
        assert_eq!(measures("Listed").len(), 2);
        let filter = &named(&output.render_plan, "Main::Lowest")["query"]["filters"][0];
        assert_eq!(filter["expression"]["name"], "Sales (range or empty)");
        assert_eq!(filter["op"], "eq");
        assert_eq!(filter["values"], json!([true]));
        for plan in [&output.render_plan, &stored] {
            let rule = plan["interactions"]
                .as_array()
                .unwrap()
                .iter()
                .find(|item| item["kind"] == "page_navigation")
                .unwrap();
            assert_eq!(rule["target"], "Highest");
            let button = named(plan, rule["source"].as_str().unwrap());
            assert_eq!(button["title"], "See more");
            assert!(button["query"].is_null());
        }
    }

    #[tokio::test]
    async fn reference_lines_reach_the_stored_presentation() {
        let view = "<datasource-dependencies datasource='ds'/></view>";
        let line = "<panes><pane><mark class='Bar'/><reference-line axis-column='[ds].[max:Double:qk]' formula='average' id='refline0' label-type='automatic' scope='per-table' value-column='[ds].[max:Double:qk]'/></pane></panes>";
        let output = compiled(&WORKBOOK.replace(view, &format!("{view}{line}"))).await;
        let mut pages = output.presentation_ir["pages"].as_array().unwrap().iter();
        let page = pages.find(|page| page["name"] == "Highest").unwrap();
        let lines = &page["visuals"][0]["properties"]["reference_lines"];
        assert_eq!(lines.as_array().unwrap().len(), 1, "{lines}");
        assert_eq!(lines[0]["compute"], "average");
        assert_eq!(lines[0]["scope"], "table");
    }

    #[tokio::test]
    async fn authored_looks_reach_the_stored_plan() {
        let output = compiled(&WORKBOOK.replace("</zones>", "<zone id='3' type-v2='title' x='0' y='90000' w='100000' h='10000'><formatted-text><run bold='true' fontsize='18'>Overview</run></formatted-text><zone-style><format attr='background-color' value='#dfedeb'/><format attr='padding' value='6'/></zone-style></zone><zone id='4' type-v2='text' x='0' y='80000' w='1000' h='1000'><formatted-text><run bold='true'>Select a region from the list</run></formatted-text></zone></zones>")).await;
        let page = output.presentation_ir["pages"]
            .as_array()
            .unwrap()
            .iter()
            .find(|page| page["name"] == "Main")
            .unwrap();
        let shown = |id: &str| {
            page["visuals"]
                .as_array()
                .unwrap()
                .iter()
                .find(|visual| visual["visual_id"] == id)
                .unwrap()
        };
        let title = shown("Main::title_2");
        let look = json!({"background_color": "#DFEDEB", "bold": true, "font_size_pt": 18.0});
        assert_eq!(title["title"], "Overview");
        assert_eq!(title["properties"]["display_style"], look);
        assert_eq!(title["geometry"]["padding"], json!([6.0, 6.0, 6.0, 6.0]));
        assert_eq!(title["style"]["background_color"], "#DFEDEB");
        assert_eq!(title["style"]["primary_color"], "#111827");
        let note = &shown("Main::text_3")["properties"];
        assert!(note.get("paragraphs").is_none());
        assert_eq!(note["display_style"], json!({"bold": true}));
        let plain = shown("Main::Lowest");
        assert_eq!(plain["style"], default_theme());
        assert_eq!(plain["properties"], json!({}));
        let stored = derive_render_plan(
            &output.semantic_model,
            &output.presentation_ir,
            &output.interaction_ir,
        )
        .unwrap();
        for plan in [&output.render_plan, &stored] {
            assert_eq!(named(plan, "Main::title_2")["properties"], look);
        }
    }
}
