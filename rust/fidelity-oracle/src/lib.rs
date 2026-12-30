mod oracle;

use serde::de::{MapAccess, Visitor};
use serde::{Deserialize, Deserializer};
use serde_json::{Map, Value, json, value::RawValue};
use std::collections::HashSet;
use std::fmt;
use std::io::{self, Write};

pub const PROTOCOL: &str = "dataviz.fidelity_oracle.v1";
pub const MAX_BYTES: usize = 16 * 1024 * 1024;
pub const MAX_FILE_BYTES: usize = 8 * 1024 * 1024;
pub const MAX_NODES: usize = 200_000;
pub const MAX_DEPTH: usize = 64;
pub const MAX_STRING: usize = 16_384;
pub const MAX_FILES: usize = 4_096;
pub const MAX_ITEMS: usize = 8_192;
const MAX_ESCAPE_BYTES: usize = 10;

#[derive(Debug)]
pub enum OracleError {
    InvalidInput(String),
    Budget(String),
    Internal(String),
}

impl fmt::Display for OracleError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidInput(msg) | Self::Budget(msg) | Self::Internal(msg) => f.write_str(msg),
        }
    }
}

impl std::error::Error for OracleError {}

pub type Result<T> = std::result::Result<T, OracleError>;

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
        return Err(OracleError::Budget("byte bound".into()));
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
                    depth = depth
                        .checked_sub(1)
                        .ok_or_else(|| OracleError::Budget("invalid nesting".into()))?;
                }
                b',' | b':' => nodes += 1,
                _ => {}
            }
            if depth > MAX_DEPTH || nodes > MAX_NODES {
                return Err(OracleError::Budget("structural bound".into()));
            }
        }
    }
    if quoted || depth != 0 {
        return Err(OracleError::Internal("invalid JSON".into()));
    }
    Ok(())
}

fn strict(raw: &RawValue, depth: usize, nodes: &mut usize) -> Result<Value> {
    *nodes += 1;
    if depth > MAX_DEPTH || *nodes > MAX_NODES {
        return Err(OracleError::Budget("structural bound".into()));
    }
    match raw.get().as_bytes().first() {
        Some(b'{') => {
            let pairs: Pairs<'_> = serde_json::from_str(raw.get())
                .map_err(|_| OracleError::Internal("invalid object".into()))?;
            let mut result = Map::new();
            for (key, value) in pairs.0 {
                result.insert(key, strict(value, depth + 1, nodes)?);
            }
            Ok(Value::Object(result))
        }
        Some(b'[') => {
            let values: Vec<&RawValue> = serde_json::from_str(raw.get())
                .map_err(|_| OracleError::Internal("invalid array".into()))?;
            let mut result = Vec::with_capacity(values.len().min(MAX_ITEMS));
            for value in values {
                result.push(strict(value, depth + 1, nodes)?);
            }
            Ok(Value::Array(result))
        }
        _ => {
            let value: Value = serde_json::from_str(raw.get())
                .map_err(|_| OracleError::Internal("invalid scalar".into()))?;
            match &value {
                Value::String(text) if text.len() > MAX_FILE_BYTES => {
                    return Err(OracleError::Budget("string bound".into()));
                }
                Value::Number(number) if number.to_string().len() > 1024 => {
                    return Err(OracleError::Budget("number bound".into()));
                }
                Value::Number(number)
                    if !number.is_i64()
                        && !number.is_u64()
                        && number.to_string().contains(['.', 'e', 'E'])
                        && !number.as_f64().is_some_and(f64::is_finite) =>
                {
                    return Err(OracleError::InvalidInput("nonfinite".into()));
                }
                _ => {}
            }
            Ok(value)
        }
    }
}

pub fn parse(input: &[u8]) -> Result<Value> {
    preflight(input)?;
    let raw: &RawValue =
        serde_json::from_slice(input).map_err(|_| OracleError::Internal("invalid JSON".into()))?;
    strict(raw, 0, &mut 0)
}

fn keys<'a>(
    value: &'a Value,
    required: &[&str],
    optional: &[&str],
) -> Result<&'a Map<String, Value>> {
    let object = value
        .as_object()
        .ok_or_else(|| OracleError::Internal("object required".into()))?;
    if required.iter().any(|key| !object.contains_key(*key))
        || object
            .keys()
            .any(|key| !required.contains(&key.as_str()) && !optional.contains(&key.as_str()))
    {
        return Err(OracleError::Internal("closed shape".into()));
    }
    Ok(object)
}

fn items<'a>(value: &'a Value, key: &str, cap: usize) -> Result<&'a [Value]> {
    let values = value[key]
        .as_array()
        .ok_or_else(|| OracleError::Internal("array required".into()))?;
    if values.len() > cap {
        return Err(OracleError::Budget("collection bound".into()));
    }
    Ok(values)
}

fn text<'a>(value: &'a Value, key: &str) -> Result<&'a str> {
    let s = value[key]
        .as_str()
        .ok_or_else(|| OracleError::Internal("string required".into()))?;
    if s.len() > MAX_STRING {
        return Err(OracleError::Budget("string bound".into()));
    }
    Ok(s)
}

fn boolean(value: &Value, key: &str) -> Result<bool> {
    value[key]
        .as_bool()
        .ok_or_else(|| OracleError::Internal("boolean required".into()))
}

fn finite_f64(value: &Value, key: &str) -> Result<f64> {
    let num = value[key]
        .as_f64()
        .ok_or_else(|| OracleError::Internal("number required".into()))?;
    if !num.is_finite() {
        return Err(OracleError::InvalidInput("nonfinite number".into()));
    }
    Ok(num)
}

fn validate_request(request: &Value) -> Result<()> {
    keys(
        request,
        &[
            "protocol",
            "destination",
            "origin",
            "tolerances",
            "model",
            "project",
            "presentation",
            "interaction",
            "value_checks",
            "forecasts",
            "accepted",
            "evidence",
            "reviewed_by",
            "notes",
            "repr_escapes",
        ],
        &[],
    )?;
    if text(request, "protocol")? != PROTOCOL {
        return Err(OracleError::Internal("protocol".into()));
    }
    if dataviz_pycompat::strip(text(request, "destination")?).is_empty() {
        return Err(OracleError::InvalidInput("destination is required".into()));
    }
    if !["tableau", "power_bi", "unknown"].contains(&text(request, "origin")?) {
        return Err(OracleError::InvalidInput("origin".into()));
    }
    boolean(request, "accepted")?;
    text(request, "reviewed_by")?;
    text(request, "notes")?;

    let escapes = request["repr_escapes"]
        .as_object()
        .ok_or_else(|| OracleError::Internal("repr_escapes".into()))?;
    if escapes.len() > MAX_ITEMS {
        return Err(OracleError::Budget("repr_escapes bound".into()));
    }
    for (k, v) in escapes {
        if k.chars().count() != 1 {
            return Err(OracleError::Internal("repr_escapes key".into()));
        }
        let val = v
            .as_str()
            .ok_or_else(|| OracleError::Internal("repr_escapes val".into()))?;
        if val.len() > MAX_ESCAPE_BYTES {
            return Err(OracleError::Budget("repr_escapes val bound".into()));
        }
    }

    let tol = &request["tolerances"];
    keys(
        tol,
        &[
            "value_abs",
            "value_rel",
            "geometry_abs",
            "confidence_native",
            "confidence_extended",
            "confidence_approximate",
        ],
        &[],
    )?;
    for key in ["value_abs", "value_rel", "geometry_abs"] {
        if finite_f64(tol, key)? < 0.0 {
            return Err(OracleError::InvalidInput(format!(
                "Tolerances.{key} must be non-negative"
            )));
        }
    }
    for key in [
        "confidence_native",
        "confidence_extended",
        "confidence_approximate",
    ] {
        let v = finite_f64(tol, key)?;
        if !(0.0..=1.0).contains(&v) {
            return Err(OracleError::InvalidInput(format!(
                "Tolerances.{key} must be in [0.0, 1.0]"
            )));
        }
    }

    let model = &request["model"];
    keys(
        model,
        &[
            "name",
            "entities",
            "metrics",
            "relationships",
            "parameters",
            "filters",
        ],
        &[],
    )?;
    text(model, "name")?;
    let mut total_fields = 0usize;
    for entity in items(model, "entities", MAX_ITEMS)? {
        keys(entity, &["name", "fields"], &[])?;
        text(entity, "name")?;
        let fields = items(entity, "fields", MAX_ITEMS)?;
        total_fields += fields.len();
        if total_fields > MAX_ITEMS {
            return Err(OracleError::Budget("field bound".into()));
        }
        for field in fields {
            keys(field, &["name"], &[])?;
            text(field, "name")?;
        }
    }
    for metric in items(model, "metrics", MAX_ITEMS)? {
        keys(metric, &["name"], &["entity"])?;
        text(metric, "name")?;
        if metric.get("entity").is_some() {
            text(metric, "entity")?;
        }
    }
    for rel in items(model, "relationships", MAX_ITEMS)? {
        keys(rel, &["name", "from_entity", "to_entity"], &[])?;
        text(rel, "name")?;
        text(rel, "from_entity")?;
        text(rel, "to_entity")?;
    }
    for param in items(model, "parameters", MAX_ITEMS)? {
        keys(param, &["name"], &[])?;
        text(param, "name")?;
    }
    for flt in items(model, "filters", MAX_ITEMS)? {
        keys(flt, &["name", "operator"], &[])?;
        text(flt, "name")?;
        text(flt, "operator")?;
    }

    let project = &request["project"];
    keys(project, &["files"], &[])?;
    let mut total_file_bytes = 0usize;
    for file in items(project, "files", MAX_FILES)? {
        keys(file, &["relative_path", "kind", "content"], &[])?;
        let path = text(file, "relative_path")?;
        if path.is_empty()
            || path.contains('\\')
            || path.starts_with('/')
            || path.split('/').any(|seg| seg == "..")
        {
            return Err(OracleError::InvalidInput(
                "invalid PBIPFile relative_path".into(),
            ));
        }
        let kind = text(file, "kind")?;
        if !["pbip_entry", "platform", "pbir_json", "tmdl"].contains(&kind) {
            return Err(OracleError::InvalidInput("invalid PBIPFile kind".into()));
        }
        let content = file["content"]
            .as_str()
            .ok_or_else(|| OracleError::Internal("content string required".into()))?;
        if content.len() > MAX_FILE_BYTES {
            return Err(OracleError::Budget("PBIPFile content bound".into()));
        }
        total_file_bytes += content.len();
        if total_file_bytes > MAX_BYTES {
            return Err(OracleError::Budget("total file byte bound".into()));
        }
    }

    if !request["presentation"].is_null() {
        let pres = &request["presentation"];
        keys(pres, &["pages"], &[])?;
        let mut total_visuals = 0usize;
        for page in items(pres, "pages", MAX_ITEMS)? {
            keys(
                page,
                &[
                    "page_id",
                    "name",
                    "display_name",
                    "width",
                    "height",
                    "visuals",
                ],
                &[],
            )?;
            text(page, "page_id")?;
            text(page, "name")?;
            text(page, "display_name")?;
            finite_f64(page, "width")?;
            finite_f64(page, "height")?;
            for visual in items(page, "visuals", MAX_ITEMS)? {
                total_visuals += 1;
                if total_visuals > MAX_ITEMS {
                    return Err(OracleError::Budget("visual bound".into()));
                }
                keys(
                    visual,
                    &["visual_id", "intent", "title", "geometry", "bindings"],
                    &[],
                )?;
                text(visual, "visual_id")?;
                text(visual, "intent")?;
                text(visual, "title")?;
                let geom = &visual["geometry"];
                keys(geom, &["x", "y", "width", "height"], &[])?;
                for gkey in ["x", "y", "width", "height"] {
                    finite_f64(geom, gkey)?;
                }
                for binding in items(visual, "bindings", MAX_ITEMS)? {
                    keys(binding, &["field_name"], &["role", "entity"])?;
                    text(binding, "field_name")?;
                    for key in ["role", "entity"] {
                        if binding.get(key).is_some() {
                            text(binding, key)?;
                        }
                    }
                }
            }
        }
    }

    if !request["interaction"].is_null() {
        let inter = &request["interaction"];
        keys(inter, &["global_filters", "pages"], &[])?;
        for gf in items(inter, "global_filters", MAX_ITEMS)? {
            keys(gf, &["name", "operator"], &[])?;
            text(gf, "name")?;
            text(gf, "operator")?;
        }
        for page in items(inter, "pages", MAX_ITEMS)? {
            keys(page, &["page_id", "filters", "cross_filters"], &[])?;
            text(page, "page_id")?;
            for flt in items(page, "filters", MAX_ITEMS)? {
                keys(flt, &["name", "operator"], &[])?;
                text(flt, "name")?;
                text(flt, "operator")?;
            }
            for cf in items(page, "cross_filters", MAX_ITEMS)? {
                keys(
                    cf,
                    &[
                        "rule_id",
                        "source_visual_id",
                        "target_visual_ids",
                        "behavior",
                        "bidirectional",
                    ],
                    &[],
                )?;
                text(cf, "rule_id")?;
                text(cf, "source_visual_id")?;
                text(cf, "behavior")?;
                boolean(cf, "bidirectional")?;
                for target in items(cf, "target_visual_ids", MAX_ITEMS)? {
                    let t = target
                        .as_str()
                        .ok_or_else(|| OracleError::Internal("target string required".into()))?;
                    if t.len() > MAX_STRING {
                        return Err(OracleError::Budget("target bound".into()));
                    }
                }
            }
        }
    }

    for vc in items(request, "value_checks", MAX_ITEMS)? {
        keys(
            vc,
            &["name", "expected", "actual", "source_id", "element_kind"],
            &[],
        )?;
        if text(vc, "name")?.is_empty()
            || text(vc, "source_id")?.is_empty()
            || dataviz_pycompat::strip(text(vc, "element_kind")?).is_empty()
        {
            return Err(OracleError::InvalidInput("invalid ValueCheck".into()));
        }
        finite_f64(vc, "expected")?;
        finite_f64(vc, "actual")?;
    }

    for fc in items(request, "forecasts", MAX_ITEMS)? {
        keys(
            fc,
            &[
                "name",
                "source_id",
                "trace_path",
                "algorithm",
                "limitations",
            ],
            &[],
        )?;
        if dataviz_pycompat::strip(text(fc, "name")?).is_empty()
            || text(fc, "source_id")?.is_empty()
        {
            return Err(OracleError::InvalidInput(
                "invalid ForecastAssessment".into(),
            ));
        }
        text(fc, "trace_path")?;
        text(fc, "algorithm")?;
        for lim in items(fc, "limitations", MAX_ITEMS)? {
            let s = lim
                .as_str()
                .ok_or_else(|| OracleError::Internal("limitation string required".into()))?;
            if s.len() > MAX_STRING {
                return Err(OracleError::Budget("limitation bound".into()));
            }
        }
    }

    for ev in items(request, "evidence", MAX_ITEMS)? {
        keys(ev, &["kind", "locator", "description"], &[])?;
        let kind = text(ev, "kind")?;
        let locator = text(ev, "locator")?;
        text(ev, "description")?;
        oracle::validate_evidence_fields(kind, locator)?;
    }

    Ok(())
}

fn value_budget(value: &Value, depth: usize, nodes: &mut usize, bytes: &mut usize) -> Result<()> {
    *nodes += 1;
    if depth > MAX_DEPTH || *nodes > MAX_NODES {
        return Err(OracleError::Budget("value budget".into()));
    }
    match value {
        Value::String(text) => {
            if text.len() > MAX_FILE_BYTES {
                return Err(OracleError::Budget("string budget".into()));
            }
            *bytes += text.len();
        }
        Value::Number(number) => {
            let raw = number.to_string();
            if raw.len() > 1024
                || raw.contains(['.', 'e', 'E']) && !number.as_f64().is_some_and(f64::is_finite)
            {
                return Err(OracleError::Budget("number budget".into()));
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
                    return Err(OracleError::Budget("key budget".into()));
                }
                *bytes += key.len();
                value_budget(item, depth + 1, nodes, bytes)?;
            }
        }
        _ => {}
    }
    if *bytes > MAX_BYTES || *nodes * 256 + *bytes * 4 > 128 * 1024 * 1024 {
        return Err(OracleError::Budget("memory estimate".into()));
    }
    Ok(())
}

pub fn assess_request(request: &Value) -> Result<Value> {
    value_budget(request, 0, &mut 0, &mut 0)?;
    validate_request(request)?;
    oracle::assess(request)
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

pub fn execute_bytes(input: &[u8]) -> Vec<u8> {
    match parse(input).and_then(|request| assess_request(&request)) {
        Ok(report) => {
            let mut output = Output(Vec::new());
            if serde_json::to_writer(
                &mut output,
                &json!({"protocol": PROTOCOL, "status": "ok", "report": report}),
            )
            .is_ok()
            {
                return output.0;
            }
            br#"{"protocol":"dataviz.fidelity_oracle.v1","status":"error","code":"output_limit","message":"output exceeded budget"}"#.to_vec()
        }
        Err(OracleError::InvalidInput(message)) => {
            let mut output = Output(Vec::new());
            if serde_json::to_writer(
                &mut output,
                &json!({"protocol": PROTOCOL, "status": "error", "code": "invalid_input", "message": message}),
            )
            .is_ok()
            {
                return output.0;
            }
            br#"{"protocol":"dataviz.fidelity_oracle.v1","status":"error","code":"invalid_input","message":"invalid input"}"#.to_vec()
        }
        Err(OracleError::Budget(_)) => {
            br#"{"protocol":"dataviz.fidelity_oracle.v1","status":"error","code":"bounds","message":"request exceeded resource budget"}"#.to_vec()
        }
        Err(OracleError::Internal(_)) => {
            br#"{"protocol":"dataviz.fidelity_oracle.v1","status":"error","code":"error","message":"fidelity oracle failed"}"#.to_vec()
        }
    }
}
