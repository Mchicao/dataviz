mod compiler;
pub use compiler::analysis_plan;

use serde::de::{MapAccess, Visitor};
use serde::{Deserialize, Deserializer};
use serde_json::{Map, Value, json, value::RawValue};
use std::collections::{BTreeSet, HashSet};
use std::fmt;
use std::io::{self, Write};

pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
pub const MAX_BYTES: usize = 4 * 1024 * 1024;
pub const MAX_NODES: usize = 100_000;
pub const MAX_DEPTH: usize = 64;
pub const MAX_STRING: usize = 16_384;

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

fn keys<'a>(
    value: &'a Value,
    required: &[&str],
    optional: &[&str],
) -> Result<&'a Map<String, Value>> {
    let object = value.as_object().ok_or("object required")?;
    if required.iter().any(|key| !object.contains_key(*key))
        || object
            .keys()
            .any(|key| !required.contains(&key.as_str()) && !optional.contains(&key.as_str()))
    {
        return Err("closed shape".into());
    }
    Ok(object)
}

fn items<'a>(value: &'a Value, key: &str, cap: usize) -> Result<&'a [Value]> {
    let values = value[key].as_array().ok_or("array required")?;
    if values.len() > cap {
        return Err("collection bound".into());
    }
    Ok(values)
}

fn text(value: &Value, key: &str) -> Result<()> {
    value[key]
        .as_str()
        .ok_or("string required")
        .map(|_| ())
        .map_err(Into::into)
}

fn boolean(value: &Value, key: &str) -> Result<()> {
    value[key]
        .as_bool()
        .ok_or("boolean required")
        .map(|_| ())
        .map_err(Into::into)
}

fn expression(value: &Value, depth: usize) -> Result<()> {
    if depth > 32 {
        return Err("expression depth".into());
    }
    keys(
        value,
        &[
            "kind",
            "name",
            "entity",
            "value",
            "data_type",
            "op",
            "distinct",
            "children",
        ],
        &[],
    )?;
    for key in ["kind", "name", "entity", "data_type", "op"] {
        text(value, key)?;
    }
    boolean(value, "distinct")?;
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
    .contains(&value["kind"].as_str().ok_or("kind")?)
    {
        return Err("expression kind".into());
    }
    for child in items(value, "children", 128)? {
        expression(child, depth + 1)?;
    }
    Ok(())
}

pub fn query_source<'a>(
    sources: &'a BTreeSet<String>,
    grouped: bool,
    lookups: &Value,
) -> Option<&'a str> {
    if sources.len() == 1 {
        return sources.first().map(String::as_str);
    }
    if !grouped {
        return None;
    }
    let mut candidates = sources.iter().filter(|fact| {
        let Some(fields) = lookups.get(fact.as_str()).and_then(Value::as_array) else {
            return false;
        };
        let dimensions: HashSet<_> = fields.iter().filter_map(Value::as_str).collect();
        sources
            .iter()
            .all(|s| s == *fact || dimensions.contains(s.as_str()))
    });
    let fact = candidates.next()?;
    candidates.next().is_none().then_some(fact.as_str())
}

pub fn nonnegative_integer(value: &Value) -> bool {
    value.as_number().is_some_and(|number| {
        let text = number.to_string();
        !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit())
    })
}

pub fn custom_spec(value: &Value) -> Result<dataviz_custom_visual::CustomVisualSpec> {
    dataviz_custom_visual::parse_spec(value).map_err(|error| match error {
        dataviz_custom_visual::Error::Value(message)
        | dataviz_custom_visual::Error::Type(message) => message.into(),
    })
}

const SECONDARY_ROLES: [&str; 6] = ["series", "color", "column", "tooltip", "size", "label"];
const DATA_REDUCTION_DEFAULTS: [(&str, &str, Option<u64>); 31] = [
    ("tableEx", "window", Some(500)),
    ("matrix", "window", Some(500)),
    ("pivotTable", "window", Some(500)),
    ("slicer", "window", Some(200)),
    ("multiRowCard", "window", Some(200)),
    ("barChart", "window", Some(500)),
    ("clusteredBarChart", "window", Some(500)),
    ("stackedBarChart", "window", Some(500)),
    ("hundredPercentStackedBarChart", "window", Some(500)),
    ("columnChart", "window", Some(500)),
    ("clusteredColumnChart", "window", Some(500)),
    ("stackedColumnChart", "window", Some(500)),
    ("hundredPercentStackedColumnChart", "window", Some(500)),
    ("lineStackedColumnComboChart", "window", Some(500)),
    ("lineClusteredColumnComboChart", "window", Some(500)),
    ("ribbonChart", "window", Some(500)),
    ("pieChart", "top", Some(1000)),
    ("donutChart", "top", Some(1000)),
    ("filledMap", "top", Some(500)),
    ("shapeMap", "top", Some(500)),
    ("map", "top", Some(3500)),
    ("azureMap", "top", Some(30000)),
    ("funnel", "top", Some(3500)),
    ("treemap", "top", Some(500)),
    ("waterfallChart", "top", Some(3500)),
    ("kpi", "bottom", Some(3500)),
    ("lineChart", "line_sampling", None),
    ("areaChart", "line_sampling", None),
    ("stackedAreaChart", "line_sampling", None),
    ("hundredPercentStackedAreaChart", "line_sampling", None),
    ("scatterChart", "high_density_sampling", Some(3500)),
];

pub fn initial_window(mut query: Value, reduction: Option<&Value>) -> Value {
    if reduction.is_some_and(|r| r["paged"] == true) {
        query["offset"] = Value::from(0);
    }
    query
}

pub fn data_reduction(
    pbir_type: &str,
    roles: &[(String, String)],
    aggregates: &[Option<&str>],
    saved: Option<&Value>,
    ordered: bool,
) -> Map<String, Value> {
    let mut output = Map::new();
    let dimensions: Vec<&str> = roles
        .iter()
        .enumerate()
        .filter(|(index, (_, reference))| {
            reference.starts_with("field:") && aggregates.get(*index).copied().flatten().is_none()
        })
        .map(|(_, (role, _))| role.as_str())
        .collect();
    if dimensions.is_empty() {
        return output;
    }
    let default = DATA_REDUCTION_DEFAULTS
        .iter()
        .find(|(name, _, _)| *name == pbir_type);
    let (algorithm, count, source, mut secondary) = match (saved.filter(|v| v.is_object()), default)
    {
        (Some(saved), _) => {
            let count = match saved.get("count") {
                None | Some(Value::Null) => json!(default.and_then(|(_, _, n)| *n).unwrap_or(1000)),
                Some(value) => value.clone(),
            };
            let algorithm = saved.get("algorithm").cloned().unwrap_or(Value::Null);
            (
                algorithm,
                count,
                "saved",
                saved.get("secondary") == Some(&Value::Bool(true)),
            )
        }
        (None, Some((_, algorithm, count))) => {
            (json!(algorithm), json!(count), "documented_default", false)
        }
        (None, None) => return output,
    };
    secondary = secondary
        || dimensions.iter().any(|role| {
            let base = match role.rsplit_once('_') {
                Some((base, suffix))
                    if !suffix.is_empty() && suffix.bytes().all(|b| b.is_ascii_digit()) =>
                {
                    base
                }
                _ => role,
            };
            SECONDARY_ROLES.contains(&base)
        });
    let mut reduction = Map::new();
    reduction.insert("algorithm".to_owned(), algorithm.clone());
    reduction.insert("count".to_owned(), count.clone());
    reduction.insert("source".to_owned(), json!(source));
    let window = algorithm == "window";
    let reason = if !(window || algorithm == "top") {
        "data reduction algorithm has no exact query translation"
    } else if secondary {
        "data reduction over several grouping axes has no exact query translation"
    } else if dimensions.len() > 1 && pbir_type != "tableEx" {
        "data reduction over a grouping hierarchy has no exact query translation"
    } else if !ordered {
        "data reduction without a source sort has no deterministic query translation"
    } else {
        reduction.insert("applied".to_owned(), Value::Bool(true));
        reduction.insert("paged".to_owned(), Value::Bool(window));
        output.insert("data_reduction".to_owned(), Value::Object(reduction));
        output.insert("query_limit".to_owned(), count);
        return output;
    };
    reduction.insert("applied".to_owned(), Value::Bool(false));
    reduction.insert("reason".to_owned(), json!(reason));
    output.insert("data_reduction".to_owned(), Value::Object(reduction));
    output
}

fn validate(request: &Value) -> Result<()> {
    keys(
        request,
        &[
            "protocol",
            "model",
            "presentation",
            "interaction",
            "casefold",
            "repr_escapes",
        ],
        &[],
    )?;
    if request["protocol"] != "dataviz.render_plan.v1" {
        return Err("protocol".into());
    }
    if request["casefold"]
        .as_object()
        .ok_or("casefold")?
        .values()
        .any(|v| !v.is_string())
    {
        return Err("casefold".into());
    }
    if request["repr_escapes"]
        .as_object()
        .ok_or("repr escapes")?
        .iter()
        .any(|(key, value)| key.chars().count() != 1 || !value.is_string())
    {
        return Err("repr escapes".into());
    }
    let model = &request["model"];
    keys(
        model,
        &[
            "schema_version",
            "name",
            "entities",
            "metrics",
            "parameters",
            "filters",
        ],
        &["lookups"],
    )?;
    if model["schema_version"] != "2.0.0" {
        return Err("model version".into());
    }
    text(model, "name")?;
    let mut fields = 0;
    for entity in items(model, "entities", 256)? {
        keys(entity, &["name", "hidden", "fields"], &[])?;
        text(entity, "name")?;
        boolean(entity, "hidden")?;
        for field in items(entity, "fields", 8192)? {
            fields += 1;
            if fields > 8192 {
                return Err("field bound".into());
            }
            keys(field, &["name", "hidden", "expression"], &[])?;
            text(field, "name")?;
            boolean(field, "hidden")?;
            if !field["expression"].is_null() {
                expression(&field["expression"], 0)?;
            }
        }
    }
    for metric in items(model, "metrics", 2048)? {
        keys(
            metric,
            &["name", "hidden", "entity", "expression", "format_string"],
            &[],
        )?;
        for key in ["name", "entity", "format_string"] {
            text(metric, key)?;
        }
        boolean(metric, "hidden")?;
        expression(&metric["expression"], 0)?;
    }
    for parameter in items(model, "parameters", 256)? {
        keys(parameter, &["name"], &[])?;
        text(parameter, "name")?;
    }
    for filter in items(model, "filters", 256)? {
        keys(
            filter,
            &["name", "target", "operator", "values", "applies_to"],
            &[],
        )?;
        text(filter, "name")?;
        text(filter, "operator")?;
        expression(&filter["target"], 0)?;
        items(filter, "values", 1024)?;
        if items(filter, "applies_to", 256)?
            .iter()
            .any(|v| !v.is_string())
        {
            return Err("scope".into());
        }
    }
    let maximum_entity = items(model, "entities", 256)?
        .iter()
        .filter_map(|entity| entity["name"].as_str())
        .map(str::len)
        .max()
        .unwrap_or(0);
    if request["presentation"].is_null() {
        let mut estimate = 1024;
        for metric in items(model, "metrics", 2048)? {
            if metric["hidden"] != true {
                estimate += 512 + serde_json::to_vec(metric)?.len() * 6;
            }
        }
        for entity in items(model, "entities", 256)? {
            if entity["hidden"] == true {
                continue;
            }
            estimate += 512;
            for field in items(entity, "fields", 8192)? {
                if field["hidden"] != true {
                    estimate += 128
                        + 6 * (entity["name"].as_str().ok_or("entity")?.len()
                            + 2 * field["name"].as_str().ok_or("field")?.len());
                }
            }
            if estimate > MAX_BYTES {
                return Err("output estimate".into());
            }
        }
        if estimate > MAX_BYTES {
            return Err("output estimate".into());
        }
    }
    let mut visual_count: usize = 0;
    let mut bindings = 0;
    let mut generated = 0;
    if !request["presentation"].is_null() {
        let presentation = &request["presentation"];
        keys(presentation, &["pages"], &[])?;
        for page in items(presentation, "pages", 64)? {
            keys(page, &["page_id", "name", "display_name", "visuals"], &[])?;
            for key in ["page_id", "name", "display_name"] {
                text(page, key)?;
            }
            for visual in items(page, "visuals", 1024)? {
                visual_count += 1;
                if visual_count > 1024 {
                    return Err("visual bound".into());
                }
                keys(
                    visual,
                    &[
                        "visual_id",
                        "intent",
                        "title",
                        "is_visible",
                        "geometry",
                        "bindings",
                        "properties",
                    ],
                    &[],
                )?;
                for key in ["visual_id", "intent", "title"] {
                    text(visual, key)?;
                }
                boolean(visual, "is_visible")?;
                let geometry = &visual["geometry"];
                keys(
                    geometry,
                    &["x", "y", "width", "height", "z_index", "layout_mode"],
                    &[],
                )?;
                for key in ["x", "y", "width", "height"] {
                    if !geometry[key].is_number()
                        || !geometry[key].as_f64().is_some_and(f64::is_finite)
                    {
                        return Err("geometry".into());
                    }
                }
                if !nonnegative_integer(&geometry["z_index"]) {
                    return Err("z_index".into());
                }
                text(geometry, "layout_mode")?;
                keys(
                    &visual["properties"],
                    &[],
                    &[
                        "query_limit",
                        "data_reduction",
                        "query_unavailable_reason",
                        "pbir_visual_type",
                        "custom_visual_spec",
                        "sort_by_columns",
                    ],
                )?;
                if !visual["properties"]["custom_visual_spec"].is_null()
                    && visual["intent"] == "custom_visual"
                {
                    custom_spec(&visual["properties"]["custom_visual_spec"])?;
                }
                let list = items(visual, "bindings", 128)?;
                bindings += list.len();
                if bindings > 8192 {
                    return Err("binding bound".into());
                }
                for binding in list {
                    keys(
                        binding,
                        &[
                            "field_name",
                            "role",
                            "aggregation",
                            "sort_order",
                            "format_string",
                        ],
                        &["binding_id"],
                    )?;
                    for key in ["field_name", "role"] {
                        text(binding, key)?;
                    }
                    for key in ["binding_id", "aggregation", "sort_order", "format_string"] {
                        if !binding[key].is_null() {
                            text(binding, key)?;
                        }
                    }
                }
                generated += 2048
                    + serde_json::to_vec(visual)?.len() * 8
                    + serde_json::to_vec(&model["filters"])?.len() * 6
                    + maximum_entity
                        * 6
                        * (list.len() * 3 + model["filters"].as_array().map_or(0, Vec::len));
                if generated > MAX_BYTES {
                    return Err("output estimate".into());
                }
            }
        }
    }
    if visual_count.saturating_mul(
        fields
            + model["metrics"].as_array().map_or(0, Vec::len)
            + model["filters"].as_array().map_or(0, Vec::len),
    ) > 2_000_000
    {
        return Err("work estimate".into());
    }
    validate_interaction(&request["interaction"], visual_count, &mut generated)?;
    Ok(())
}

fn validate_interaction(value: &Value, visuals: usize, generated: &mut usize) -> Result<()> {
    if value.is_null() {
        return Ok(());
    }
    keys(value, &["pages", "global_filters"], &[])?;
    for filter in items(value, "global_filters", 256)? {
        condition(filter)?;
    }
    let mut outputs = 0;
    for page in items(value, "pages", 64)? {
        keys(
            page,
            &[
                "page_id",
                "filters",
                "cross_filters",
                "drills",
                "navigations",
                "selections",
                "tooltips",
            ],
            &[],
        )?;
        text(page, "page_id")?;
        for filter in items(page, "filters", 256)? {
            condition(filter)?;
        }
        for (key, id, required, optional) in [
            (
                "cross_filters",
                "rule_id",
                &[
                    "rule_id",
                    "source_visual_id",
                    "target_visual_ids",
                    "behavior",
                ][..],
                &[][..],
            ),
            (
                "drills",
                "drill_id",
                &["drill_id", "target_visual_id"][..],
                &[][..],
            ),
            (
                "navigations",
                "action_id",
                &["action_id", "trigger_source_id", "target_page_id", "kind"][..],
                &[][..],
            ),
            ("selections", "selection_id", &["selection_id"][..], &[][..]),
            ("tooltips", "tooltip_id", &["tooltip_id"][..], &[][..]),
        ] {
            for item in items(page, key, 256)? {
                keys(item, required, optional)?;
                text(item, id)?;
                for field in required {
                    if *field != "target_visual_ids"
                        && !(*field == "target_page_id" && item[*field].is_null())
                    {
                        text(item, field)?;
                    }
                }
                outputs += if key == "cross_filters" {
                    let targets = items(item, "target_visual_ids", 1024)?;
                    if targets.iter().any(|v| !v.is_string()) {
                        return Err("target".into());
                    }
                    if !["none", "filter", "highlight"]
                        .contains(&item["behavior"].as_str().ok_or("behavior")?)
                    {
                        return Err("behavior".into());
                    }
                    for target in targets {
                        *generated += 256
                            + 6 * (item["rule_id"].as_str().ok_or("rule")?.len()
                                + item["source_visual_id"].as_str().ok_or("source")?.len()
                                + 2 * target.as_str().ok_or("target")?.len());
                        if *generated > MAX_BYTES {
                            return Err("interaction output estimate".into());
                        }
                    }
                    targets.len()
                } else {
                    1
                };
                if outputs > 4096 {
                    return Err("interaction output bound".into());
                }
            }
        }
    }
    *generated += serde_json::to_vec(value)?.len() * (visuals + 2);
    if *generated > MAX_BYTES {
        return Err("output estimate".into());
    }
    Ok(())
}

fn condition(value: &Value) -> Result<()> {
    keys(
        value,
        &[
            "filter_id",
            "scope",
            "target_visual_ids",
            "target_field",
            "operator",
            "values",
        ],
        &[],
    )?;
    for key in ["filter_id", "scope", "target_field", "operator"] {
        text(value, key)?;
    }
    if items(value, "target_visual_ids", 1024)?
        .iter()
        .any(|v| !v.is_string())
    {
        return Err("target".into());
    }
    if items(value, "values", 1024)?
        .iter()
        .any(|v| v.is_array() || v.is_object())
    {
        return Err("scalar".into());
    }
    Ok(())
}

struct Output(Vec<u8>);

impl Write for Output {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if self.0.len() + bytes.len() > MAX_BYTES {
            return Err(io::Error::other("output bound"));
        }
        self.0.extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

pub fn compile(request: &Value) -> Result<Value> {
    value_budget(request, 0, &mut 0, &mut 0)?;
    validate(request)?;
    compiler::compile(
        &request["model"],
        (!request["presentation"].is_null()).then_some(&request["presentation"]),
        (!request["interaction"].is_null()).then_some(&request["interaction"]),
        &request["casefold"],
        &request["repr_escapes"],
    )
}

fn value_budget(value: &Value, depth: usize, nodes: &mut usize, bytes: &mut usize) -> Result<()> {
    *nodes += 1;
    if depth > MAX_DEPTH || *nodes > MAX_NODES {
        return Err("value budget".into());
    }
    match value {
        Value::String(text) => {
            if text.len() > MAX_STRING {
                return Err("string budget".into());
            }
            *bytes += text.len();
        }
        Value::Number(number) => {
            let raw = number.to_string();
            if raw.len() > 1024
                || raw.contains(['.', 'e', 'E']) && !number.as_f64().is_some_and(f64::is_finite)
            {
                return Err("number budget".into());
            }
            *bytes += raw.len();
        }
        Value::Array(items) => {
            for item in items {
                value_budget(item, depth + 1, nodes, bytes)?;
            }
        }
        Value::Object(items) => {
            for (key, item) in items {
                if key.len() > MAX_STRING {
                    return Err("key budget".into());
                }
                *bytes += key.len();
                value_budget(item, depth + 1, nodes, bytes)?;
            }
        }
        _ => {}
    }
    if *bytes > MAX_BYTES || *nodes * 256 + *bytes * 8 > 64 * 1024 * 1024 {
        return Err("memory estimate".into());
    }
    Ok(())
}

pub fn execute_bytes(input: &[u8]) -> Vec<u8> {
    let result = parse(input).and_then(|request| compile(&request));
    let mut output = Output(Vec::new());
    if let Ok(body) = result
        && serde_json::to_writer(
            &mut output,
            &json!({"protocol":"dataviz.render_plan.v1","status":"ok","body":body}),
        )
        .is_ok()
    {
        return output.0;
    }
    br#"{"protocol":"dataviz.render_plan.v1","status":"error"}"#.to_vec()
}
