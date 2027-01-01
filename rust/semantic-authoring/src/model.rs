use crate::value::{
    Equality, Object, check_keys, is_scalar, optional_bool, optional_str, ordered, py_repr, py_str,
    py_str_list, py_tuple, python_isspace, python_strip_is_empty, python_type_name, required_str,
    sorted_py_list, string, string_list, text, values_equal,
};
use dataviz_pycompat::py_isalnum;
use serde_json::Value;
use std::collections::{HashMap, HashSet};

pub const MODEL_SCHEMA_VERSION: &str = "2.0.0";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Target {
    Entity,
    Metric,
    Parameter,
    Filter,
    Relationship,
    RlsIntent,
}

impl Target {
    pub const ALL: [Target; 6] = [
        Target::Entity,
        Target::Metric,
        Target::Parameter,
        Target::Filter,
        Target::Relationship,
        Target::RlsIntent,
    ];

    pub fn parse(name: &str) -> Option<Target> {
        Target::ALL
            .into_iter()
            .find(|target| target.label() == name)
    }

    pub fn label(self) -> &'static str {
        match self {
            Target::Entity => "entity",
            Target::Metric => "metric",
            Target::Parameter => "parameter",
            Target::Filter => "filter",
            Target::Relationship => "relationship",
            Target::RlsIntent => "rls_intent",
        }
    }

    pub fn section(self) -> &'static str {
        match self {
            Target::Entity => "entities",
            Target::Metric => "metrics",
            Target::Parameter => "parameters",
            Target::Filter => "filters",
            Target::Relationship => "relationships",
            Target::RlsIntent => "rls_intents",
        }
    }

    pub fn index(self) -> usize {
        self as usize
    }

    fn keys(self) -> &'static [&'static str] {
        match self {
            Target::Entity => ENTITY_KEYS,
            Target::Metric => METRIC_KEYS,
            Target::Parameter => PARAMETER_KEYS,
            Target::Filter => FILTER_KEYS,
            Target::Relationship => RELATIONSHIP_KEYS,
            Target::RlsIntent => RLS_KEYS,
        }
    }

    pub fn parse_item(self, value: &Value) -> Result<Value, String> {
        match self {
            Target::Entity => parse_entity(value),
            Target::Metric => parse_metric(value),
            Target::Parameter => parse_parameter(value),
            Target::Filter => parse_filter(value),
            Target::Relationship => parse_relationship(value),
            Target::RlsIntent => parse_rls(value),
        }
    }
}

const DATA_TYPES: &[&str] = &[
    "string", "integer", "decimal", "boolean", "date", "datetime", "time", "binary", "variant",
    "unknown",
];
const EXPRESSION_KINDS: &[&str] = &[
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
];
const UNARY_OPS: &[&str] = &["neg", "not"];
const BINARY_OPS: &[&str] = &[
    "add", "sub", "mul", "div", "mod", "concat", "eq", "ne", "lt", "le", "gt", "ge", "and", "or",
];
const SCALAR_FUNCS: &[&str] = &[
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
    "power",
    "sqrt",
    "exp",
    "ln",
    "log10",
    "steady",
    "date_span",
    "repeat",
    "position",
];
const AGG_FUNCS: &[&str] = &[
    "sum",
    "avg",
    "count",
    "count_distinct",
    "min",
    "max",
    "median",
    "stddev_samp",
    "stddev_pop",
    "var_samp",
    "var_pop",
    "percentile",
];
const LOD_NAMES: &[&str] = &["fixed", "include", "exclude"];
const WINDOW_FUNCS: &[&str] = &["lookup", "min", "max", "sum", "size"];
const FILTER_OPS: &[&str] = &[
    "eq",
    "ne",
    "gt",
    "gte",
    "lt",
    "lte",
    "in",
    "not_in",
    "between",
    "is_null",
    "is_not_null",
    "contains",
    "not_contains",
    "starts_with",
    "ends_with",
];
const CARDINALITIES: &[&str] = &["one_to_one", "one_to_many", "many_to_one", "many_to_many"];
const CROSS_FILTERS: &[&str] = &["single", "both"];
pub const JOIN_KEY_MODES: &[&str] = &["exact", "date_part"];
const TEMPORAL_KEY_TYPES: &[&str] = &["date", "datetime"];
const OPAQUE_FORBIDDEN_LEADS: &[&str] = &[
    "select", "insert", "update", "delete", "create", "alter", "drop", "truncate", "merge",
    "grant", "revoke", "execute", "exec", "pragma", "attach", "detach", "vacuum", "import", "from",
    "def", "class", "lambda", "print", "eval",
];

pub const EXPRESSION_KEYS: &[&str] = &[
    "kind",
    "value",
    "data_type",
    "name",
    "entity",
    "op",
    "distinct",
    "children",
];
pub const FIELD_KEYS: &[&str] = &[
    "name",
    "data_type",
    "is_key",
    "nullable",
    "hidden",
    "description",
    "source_column",
    "expression",
];
pub const GRAIN_KEYS: &[&str] = &["fields", "description"];
pub const ENTITY_KEYS: &[&str] = &["name", "fields", "grain", "description", "hidden"];
pub const RELATIONSHIP_KEYS: &[&str] = &[
    "name",
    "from_entity",
    "from_fields",
    "to_entity",
    "to_fields",
    "cardinality",
    "cross_filter",
    "active",
    "description",
    "join_key_mode",
];
pub const METRIC_KEYS: &[&str] = &[
    "name",
    "expression",
    "entity",
    "data_type",
    "format_string",
    "description",
    "hidden",
];
pub const PARAMETER_KEYS: &[&str] = &[
    "name",
    "data_type",
    "is_set",
    "default_value",
    "allowed_values",
    "expression",
    "description",
];
pub const FILTER_KEYS: &[&str] = &[
    "name",
    "target",
    "operator",
    "values",
    "applies_to",
    "description",
    "viewer_hidden",
    "viewer_locked",
    "context",
];
pub const RLS_KEYS: &[&str] = &["name", "entity", "expression", "roles", "description"];
pub const MODEL_KEYS: &[&str] = &[
    "schema_version",
    "name",
    "description",
    "entities",
    "relationships",
    "metrics",
    "parameters",
    "filters",
    "rls_intents",
];

fn allowlist(values: &[&str]) -> String {
    sorted_py_list(values)
}

fn data_type(object: &Object, key: &str, required: Option<&str>) -> Result<Value, String> {
    match object.get(key) {
        None => match required {
            Some(label) => Err(format!("{label} {key} is required")),
            None => Ok(string("unknown")),
        },
        Some(Value::String(name)) if DATA_TYPES.contains(&name.as_str()) => {
            Ok(string(name.clone()))
        }
        Some(Value::String(name)) => Err(format!(
            "invalid data_type: {} (expected one of {})",
            py_str(name),
            py_str_list(DATA_TYPES)
        )),
        Some(other) => Err(format!(
            "data_type must be str or DataType, not {}",
            python_type_name(other)
        )),
    }
}

fn expression_data_type(object: &Object) -> Result<Value, String> {
    match object.get("data_type") {
        Some(Value::String(name)) if name == "timestamp" => Ok(string(name.clone())),
        _ => data_type(object, "data_type", None),
    }
}

fn opaque_has_forbidden_lead(body: &str) -> bool {
    let rest = body.trim_start_matches(python_isspace);
    let folded: Vec<char> = rest
        .chars()
        .take(9)
        .map(|character| match character {
            '\u{17f}' => 's',
            '\u{130}' | '\u{131}' => 'i',
            '\u{212a}' => 'k',
            other => other.to_ascii_lowercase(),
        })
        .collect();
    let following = |length: usize| rest.chars().nth(length);
    OPAQUE_FORBIDDEN_LEADS.iter().any(|keyword| {
        let length = keyword.chars().count();
        folded.len() >= length
            && folded[..length].iter().copied().eq(keyword.chars())
            && !following(length).is_some_and(|next| py_isalnum(next) || next == '_')
    })
}

pub fn parse_expression(raw: &Value) -> Result<Value, String> {
    let object = raw.as_object().ok_or("expression must be an object")?;
    check_keys(object, EXPRESSION_KEYS, "expression")?;
    let children_raw: &[Value] = match object.get("children") {
        None => &[],
        Some(Value::Array(items)) => items,
        Some(_) => return Err("expression children must be a list".to_owned()),
    };
    if children_raw.iter().any(|child| !child.is_object()) {
        return Err("expression child must be an object".to_owned());
    }
    let kind = required_str(object, "kind", "expression")?;
    let value = object.get("value").cloned().unwrap_or(Value::Null);
    let data_type = expression_data_type(object)?;
    let name = optional_str(object, "name", "expression")?;
    let entity = optional_str(object, "entity", "expression")?;
    let op = optional_str(object, "op", "expression")?;
    let distinct = optional_bool(object, "distinct", false, "expression")?;
    let children = children_raw
        .iter()
        .map(parse_expression)
        .collect::<Result<Vec<_>, _>>()?;
    validate_expression_node(&kind, &value, &name, &entity, &op, children.len())?;
    Ok(ordered(vec![
        ("kind", string(kind)),
        ("value", value),
        ("data_type", data_type),
        ("name", string(name)),
        ("entity", string(entity)),
        ("op", string(op)),
        ("distinct", Value::Bool(distinct)),
        ("children", Value::Array(children)),
    ]))
}

fn validate_expression_node(
    kind: &str,
    value: &Value,
    name: &str,
    entity: &str,
    op: &str,
    children: usize,
) -> Result<(), String> {
    if !EXPRESSION_KINDS.contains(&kind) {
        return Err(format!(
            "expression kind not allowed: {}; allowlist={}",
            py_str(kind),
            allowlist(EXPRESSION_KINDS)
        ));
    }
    match kind {
        "literal" => {
            if children > 0 {
                return Err("literal must have no children".to_owned());
            }
            if !value.is_null() && !is_scalar(value) {
                return Err(format!(
                    "literal value must be a scalar (bool, int, float, str), got {}",
                    python_type_name(value)
                ));
            }
        }
        "lookup_map" => {
            let mapping = value.as_object();
            if name.is_empty() || mapping.is_none() || children > 0 {
                return Err("lookup_map requires a source field name and mapping value".to_owned());
            }
            if mapping
                .into_iter()
                .flatten()
                .any(|(_, item)| !item.is_null() && !is_scalar(item))
            {
                return Err("lookup_map keys and values must be scalars".to_owned());
            }
        }
        "set_membership" => {
            if name.is_empty() || entity.is_empty() || children > 0 {
                return Err("set_membership requires set name and target field".to_owned());
            }
            match value {
                Value::Null => {}
                Value::Array(items) => {
                    if let Some(item) = items
                        .iter()
                        .find(|item| !item.is_null() && !is_scalar(item))
                    {
                        return Err(format!(
                            "set_membership value items must be scalars, got {}",
                            python_type_name(item)
                        ));
                    }
                }
                other => {
                    return Err(format!(
                        "set_membership value must be a list or tuple of scalars, got {}",
                        python_type_name(other)
                    ));
                }
            }
        }
        "window" => {
            if !value.is_null() && !value.is_object() {
                return Err(format!(
                    "window value must be a mapping of table-calc metadata or None, got {}",
                    python_type_name(value)
                ));
            }
        }
        "opaque" => {
            if name != "dax" {
                return Err("opaque expression language must be 'dax'".to_owned());
            }
            let body = match value {
                Value::String(body) if !python_strip_is_empty(body) => body,
                _ => {
                    return Err(
                        "opaque dax expression requires a non-empty string value".to_owned()
                    );
                }
            };
            if opaque_has_forbidden_lead(body) {
                return Err("opaque dax expression must not carry SQL/Python source".to_owned());
            }
            if children > 0 {
                return Err("opaque dax expression must have no children".to_owned());
            }
        }
        _ if !value.is_null() => return Err(format!("{kind} expression must not have a value")),
        _ => {}
    }
    match kind {
        "field_ref" | "parameter_ref" | "measure_ref" => {
            if name.is_empty() {
                return Err(format!("{kind} requires name"));
            }
            if children > 0 {
                return Err(format!("{kind} must have no children"));
            }
        }
        "principal" if children > 0 => return Err("principal must have no children".to_owned()),
        "unary" => {
            if !UNARY_OPS.contains(&op) {
                return Err(format!(
                    "unary op not allowed: {}; allowlist={}",
                    py_str(op),
                    allowlist(UNARY_OPS)
                ));
            }
            if children != 1 {
                return Err("unary requires exactly one child".to_owned());
            }
        }
        "binary" => {
            if !BINARY_OPS.contains(&op) {
                return Err(format!(
                    "binary op not allowed: {}; allowlist={}",
                    py_str(op),
                    allowlist(BINARY_OPS)
                ));
            }
            if children != 2 {
                return Err("binary requires exactly two children".to_owned());
            }
        }
        "func" if !SCALAR_FUNCS.contains(&name) => {
            return Err(format!(
                "scalar function not allowed: {}; allowlist={}",
                py_str(name),
                allowlist(SCALAR_FUNCS)
            ));
        }
        "agg" => {
            if !AGG_FUNCS.contains(&name) {
                return Err(format!(
                    "aggregation function not allowed: {}; allowlist={}",
                    py_str(name),
                    allowlist(AGG_FUNCS)
                ));
            }
            if !(1..=2).contains(&children) {
                return Err("agg requires one or two children (expression [, filter])".to_owned());
            }
        }
        "modify" if children < 1 && name != "table_rows" => {
            return Err("modify requires a body expression".to_owned());
        }
        "conditional" if children != 3 => {
            return Err("conditional requires condition, true and false expressions".to_owned());
        }
        "lod" => {
            if !LOD_NAMES.contains(&name) {
                return Err(format!(
                    "lod name not allowed: {}; allowlist={}",
                    py_str(name),
                    allowlist(LOD_NAMES)
                ));
            }
            if children == 0 {
                return Err("lod requires a body expression".to_owned());
            }
        }
        "window" if !WINDOW_FUNCS.contains(&name) => {
            return Err(format!(
                "window function not allowed: {}; allowlist={}",
                py_str(name),
                allowlist(WINDOW_FUNCS)
            ));
        }
        _ => {}
    }
    Ok(())
}

fn object<'a>(raw: &'a Value, label: &str) -> Result<&'a Object, String> {
    raw.as_object()
        .ok_or_else(|| format!("{label} must be an object"))
}

fn optional_expression(object: &Object, key: &str, label: &str) -> Result<Value, String> {
    match object.get(key) {
        None | Some(Value::Null) => Ok(Value::Null),
        Some(raw @ Value::Object(_)) => parse_expression(raw),
        Some(_) => Err(format!("{label} expression must be an object or null")),
    }
}

fn parse_field(raw: &Value) -> Result<Value, String> {
    let object = object(raw, "field")?;
    check_keys(object, FIELD_KEYS, "field")?;
    let name = required_str(object, "name", "field")?;
    let data_type = data_type(object, "data_type", None)?;
    let is_key = optional_bool(object, "is_key", false, "field")?;
    let nullable = optional_bool(object, "nullable", true, "field")?;
    let hidden = optional_bool(object, "hidden", false, "field")?;
    let description = optional_str(object, "description", "field")?;
    let source_column = optional_str(object, "source_column", "field")?;
    let expression = optional_expression(object, "expression", "field")?;
    if name.is_empty() {
        return Err("Field.name is required".to_owned());
    }
    Ok(ordered(vec![
        ("name", string(name)),
        ("data_type", data_type),
        ("is_key", Value::Bool(is_key)),
        ("nullable", Value::Bool(nullable)),
        ("hidden", Value::Bool(hidden)),
        ("description", string(description)),
        ("source_column", string(source_column)),
        ("expression", expression),
    ]))
}

fn parse_grain(raw: Option<&Value>) -> Result<Value, String> {
    let object = match raw {
        None | Some(Value::Null) => return Ok(Value::Null),
        Some(Value::Object(object)) if object.is_empty() => return Ok(Value::Null),
        Some(Value::Object(object)) => object,
        Some(_) => return Err("grain must be an object".to_owned()),
    };
    check_keys(object, GRAIN_KEYS, "grain")?;
    let fields = string_list(object, "fields", "grain")?;
    let description = optional_str(object, "description", "grain")?;
    if fields.is_empty() {
        return Err("Grain.fields must be non-empty".to_owned());
    }
    if fields.iter().any(|field| field.as_str() == Some("")) {
        return Err("Grain.fields entries must be non-empty strings".to_owned());
    }
    Ok(ordered(vec![
        ("fields", Value::Array(fields)),
        ("description", string(description)),
    ]))
}

fn parse_entity(raw: &Value) -> Result<Value, String> {
    let object = object(raw, "entity")?;
    check_keys(object, ENTITY_KEYS, "entity")?;
    let fields_raw: &[Value] = match object.get("fields") {
        None => &[],
        Some(Value::Array(items)) => items,
        Some(_) => return Err("entity fields must be a list".to_owned()),
    };
    let name = required_str(object, "name", "entity")?;
    let fields = fields_raw
        .iter()
        .map(parse_field)
        .collect::<Result<Vec<_>, _>>()?;
    let grain = parse_grain(object.get("grain"))?;
    let description = optional_str(object, "description", "entity")?;
    let hidden = optional_bool(object, "hidden", false, "entity")?;
    if name.is_empty() {
        return Err("Entity.name is required".to_owned());
    }
    let mut seen = HashSet::with_capacity(fields.len());
    if !fields.iter().all(|field| seen.insert(text(field, "name"))) {
        return Err(format!("duplicate field names in entity {}", py_str(&name)));
    }
    if let Some(grain_fields) = grain.get("fields").and_then(Value::as_array) {
        let unknown: Vec<&str> = grain_fields
            .iter()
            .filter_map(Value::as_str)
            .filter(|field| !seen.contains(field))
            .collect();
        if !unknown.is_empty() {
            return Err(format!(
                "grain references unknown field(s) {} in entity {}",
                py_str_list(&unknown),
                py_str(&name)
            ));
        }
    }
    Ok(ordered(vec![
        ("name", string(name)),
        ("fields", Value::Array(fields)),
        ("grain", grain),
        ("description", string(description)),
        ("hidden", Value::Bool(hidden)),
    ]))
}

fn parse_relationship(raw: &Value) -> Result<Value, String> {
    let object = object(raw, "relationship")?;
    check_keys(object, RELATIONSHIP_KEYS, "relationship")?;
    let from_fields = string_list(object, "from_fields", "relationship")?;
    let to_fields = string_list(object, "to_fields", "relationship")?;
    let name = required_str(object, "name", "relationship")?;
    let from_entity = required_str(object, "from_entity", "relationship")?;
    let to_entity = required_str(object, "to_entity", "relationship")?;
    let cardinality = match object.get("cardinality") {
        None => "many_to_one".to_owned(),
        Some(_) => required_str(object, "cardinality", "relationship")?,
    };
    let cross_filter = match object.get("cross_filter") {
        None if cardinality == "many_to_many" => "both".to_owned(),
        None => "single".to_owned(),
        Some(_) => required_str(object, "cross_filter", "relationship")?,
    };
    let active = optional_bool(object, "active", true, "relationship")?;
    let description = optional_str(object, "description", "relationship")?;
    let join_key_mode = match object.get("join_key_mode") {
        None => "exact".to_owned(),
        Some(_) => required_str(object, "join_key_mode", "relationship")?,
    };
    if name.is_empty() {
        return Err("Relationship.name is required".to_owned());
    }
    if from_entity.is_empty() || to_entity.is_empty() {
        return Err("from_entity and to_entity are required".to_owned());
    }
    if from_fields.is_empty() || to_fields.is_empty() {
        return Err("from_fields and to_fields are required".to_owned());
    }
    if from_fields.len() != to_fields.len() {
        return Err(format!(
            "relationship {}: from_fields/to_fields length mismatch",
            py_str(&name)
        ));
    }
    if !CARDINALITIES.contains(&cardinality.as_str()) {
        return Err(format!("invalid cardinality: {}", py_str(&cardinality)));
    }
    if !CROSS_FILTERS.contains(&cross_filter.as_str()) {
        return Err(format!("invalid cross_filter: {}", py_str(&cross_filter)));
    }
    if !JOIN_KEY_MODES.contains(&join_key_mode.as_str()) {
        return Err(format!("invalid join_key_mode: {}", py_str(&join_key_mode)));
    }
    let date_part = join_key_mode == "date_part";
    if date_part && from_fields.len() != 1 {
        return Err(format!(
            "relationship {}: date_part requires a single key pair",
            py_str(&name)
        ));
    }
    let mut entries = vec![
        ("name", string(name)),
        ("from_entity", string(from_entity)),
        ("from_fields", Value::Array(from_fields)),
        ("to_entity", string(to_entity)),
        ("to_fields", Value::Array(to_fields)),
        ("cardinality", string(cardinality)),
        ("cross_filter", string(cross_filter)),
        ("active", Value::Bool(active)),
        ("description", string(description)),
    ];
    if date_part {
        entries.push(("join_key_mode", string(join_key_mode)));
    }
    Ok(ordered(entries))
}

fn parse_metric(raw: &Value) -> Result<Value, String> {
    let object = object(raw, "metric")?;
    check_keys(object, METRIC_KEYS, "metric")?;
    let expression_raw = match object.get("expression") {
        Some(raw @ Value::Object(_)) => raw,
        _ => return Err("metric expression must be an object".to_owned()),
    };
    let name = required_str(object, "name", "metric")?;
    let expression = parse_expression(expression_raw)?;
    let entity = optional_str(object, "entity", "metric")?;
    let data_type = data_type(object, "data_type", None)?;
    let format_string = optional_str(object, "format_string", "metric")?;
    let description = optional_str(object, "description", "metric")?;
    let hidden = optional_bool(object, "hidden", false, "metric")?;
    if name.is_empty() {
        return Err("Metric.name is required".to_owned());
    }
    Ok(ordered(vec![
        ("name", string(name)),
        ("expression", expression),
        ("entity", string(entity)),
        ("data_type", data_type),
        ("format_string", string(format_string)),
        ("description", string(description)),
        ("hidden", Value::Bool(hidden)),
    ]))
}

fn parse_parameter(raw: &Value) -> Result<Value, String> {
    let object = object(raw, "parameter")?;
    check_keys(object, PARAMETER_KEYS, "parameter")?;
    let expression_raw = match object.get("expression") {
        None | Some(Value::Null) => None,
        Some(Value::Object(inner)) if inner.is_empty() => None,
        Some(raw @ Value::Object(_)) => Some(raw),
        Some(_) => return Err("parameter expression must be an object or null".to_owned()),
    };
    let is_set = optional_bool(object, "is_set", false, "parameter")?;
    let default_value = object.get("default_value").cloned().unwrap_or(Value::Null);
    if is_set {
        match &default_value {
            Value::Null => {}
            Value::Array(items) => {
                if let Some(item) = items
                    .iter()
                    .find(|item| !item.is_null() && !is_scalar(item))
                {
                    return Err(format!(
                        "parameter default_value items must be scalars, got {}",
                        python_type_name(item)
                    ));
                }
            }
            other => {
                return Err(format!(
                    "set parameter default_value must be None or a list/tuple of scalars, got {}",
                    python_type_name(other)
                ));
            }
        }
    } else if default_value.is_array() {
        return Err("ordinary parameter default_value must be a scalar or null, not a sequence; set parameters must declare is_set=True".to_owned());
    } else if !default_value.is_null() && !is_scalar(&default_value) {
        return Err(format!(
            "parameter default_value must be a scalar or null, got {}",
            python_type_name(&default_value)
        ));
    }
    let allowed_values = match object.get("allowed_values") {
        None => Vec::new(),
        Some(Value::Array(items)) => items.clone(),
        Some(_) => return Err("parameter allowed_values must be a list".to_owned()),
    };
    if let Some(item) = allowed_values
        .iter()
        .find(|item| !item.is_null() && !is_scalar(item))
    {
        return Err(format!(
            "parameter allowed_values items must be scalars, got {}",
            python_type_name(item)
        ));
    }
    let name = required_str(object, "name", "parameter")?;
    let data_type = data_type(object, "data_type", Some("parameter"))?;
    let expression = match expression_raw {
        Some(raw) => parse_expression(raw)?,
        None => Value::Null,
    };
    let description = optional_str(object, "description", "parameter")?;
    if name.is_empty() {
        return Err("Parameter.name is required".to_owned());
    }
    Ok(ordered(vec![
        ("name", string(name)),
        ("data_type", data_type),
        ("is_set", Value::Bool(is_set)),
        ("default_value", default_value),
        ("allowed_values", Value::Array(allowed_values)),
        ("expression", expression),
        ("description", string(description)),
    ]))
}

fn parse_filter(raw: &Value) -> Result<Value, String> {
    let object = object(raw, "filter")?;
    check_keys(object, FILTER_KEYS, "filter")?;
    let target_raw = match object.get("target") {
        Some(raw @ Value::Object(_)) => raw,
        _ => return Err("filter target must be an object".to_owned()),
    };
    let values = match object.get("values") {
        None => Vec::new(),
        Some(Value::Array(items)) => items.clone(),
        Some(_) => return Err("filter values must be a list".to_owned()),
    };
    if let Some(item) = values
        .iter()
        .find(|item| !item.is_null() && !is_scalar(item))
    {
        return Err(format!(
            "filter values items must be scalars, got {}",
            python_type_name(item)
        ));
    }
    let applies_to = string_list(object, "applies_to", "filter")?;
    let viewer_hidden = optional_bool(object, "viewer_hidden", false, "filter")?;
    let viewer_locked = optional_bool(object, "viewer_locked", false, "filter")?;
    let context = optional_bool(object, "context", false, "filter")?;
    let name = required_str(object, "name", "filter")?;
    let target = parse_expression(target_raw)?;
    let operator = required_str(object, "operator", "filter")?;
    let description = optional_str(object, "description", "filter")?;
    if name.is_empty() {
        return Err("Filter.name is required".to_owned());
    }
    let target_kind = text(&target, "kind");
    if target_kind != "field_ref" && target_kind != "measure_ref" {
        return Err(format!(
            "Filter.target must be a field_ref or measure_ref, got {}",
            py_str(target_kind)
        ));
    }
    if !FILTER_OPS.contains(&operator.as_str()) {
        return Err(format!(
            "filter operator not allowed: {}; allowlist={}",
            py_str(&operator),
            allowlist(FILTER_OPS)
        ));
    }
    let count = values.len();
    match operator.as_str() {
        "is_null" | "is_not_null" if count != 0 => {
            return Err(format!("{operator} takes no values"));
        }
        "between" if count != 2 => return Err(format!("{operator} requires exactly two values")),
        "in" | "not_in" if count < 1 => {
            return Err(format!("{operator} requires at least one value"));
        }
        "is_null" | "is_not_null" | "between" | "in" | "not_in" => {}
        _ if count != 1 => return Err(format!("{operator} requires exactly one value")),
        _ => {}
    }
    let mut filter = vec![
        ("name", string(name)),
        ("target", target),
        ("operator", string(operator)),
        ("values", Value::Array(values)),
        ("applies_to", Value::Array(applies_to)),
        ("description", string(description)),
        ("viewer_hidden", Value::Bool(viewer_hidden)),
        ("viewer_locked", Value::Bool(viewer_locked)),
    ];
    if context {
        filter.push(("context", Value::Bool(true)));
    }
    Ok(ordered(filter))
}

fn parse_rls(raw: &Value) -> Result<Value, String> {
    let object = object(raw, "rls_intent")?;
    check_keys(object, RLS_KEYS, "rls_intent")?;
    let expression_raw = match object.get("expression") {
        Some(raw @ Value::Object(_)) => raw,
        _ => return Err("rls_intent expression must be an object".to_owned()),
    };
    let roles = string_list(object, "roles", "rls_intent")?;
    let name = required_str(object, "name", "rls_intent")?;
    let entity = required_str(object, "entity", "rls_intent")?;
    let expression = parse_expression(expression_raw)?;
    let description = optional_str(object, "description", "rls_intent")?;
    if name.is_empty() {
        return Err("RLSIntent.name is required".to_owned());
    }
    if entity.is_empty() {
        return Err("RLSIntent.entity is required".to_owned());
    }
    Ok(ordered(vec![
        ("name", string(name)),
        ("entity", string(entity)),
        ("expression", expression),
        ("roles", Value::Array(roles)),
        ("description", string(description)),
    ]))
}

pub fn parse_semantic_item(target: &str, raw: &Value) -> Result<Value, String> {
    let target = Target::parse(target)
        .ok_or_else(|| format!("unknown semantic authoring target: {}", py_str(target)))?;
    let object = raw
        .as_object()
        .ok_or("semantic authoring payload must be an object")?;
    check_keys(
        object,
        target.keys(),
        &format!("{} payload", target.label()),
    )?;
    target.parse_item(raw)
}

#[derive(Debug, Clone, PartialEq)]
pub struct SemanticModel {
    pub name: String,
    pub description: String,
    pub sections: [Vec<Value>; 6],
}

impl SemanticModel {
    pub fn parse(raw: &Value) -> Result<SemanticModel, String> {
        let object = raw.as_object().ok_or("semantic model must be an object")?;
        check_keys(object, MODEL_KEYS, "semantic model")?;
        let received = object.get("schema_version").unwrap_or(&Value::Null);
        if received.as_str() != Some(MODEL_SCHEMA_VERSION) {
            return Err(format!(
                "schema_version incompatible: expected {}, received {}",
                py_str(MODEL_SCHEMA_VERSION),
                py_repr(received)
            ));
        }
        let name = required_str(object, "name", "semantic model")?;
        let description = optional_str(object, "description", "semantic model")?;
        let mut sections: [Vec<Value>; 6] = Default::default();
        for target in [
            Target::Entity,
            Target::Relationship,
            Target::Metric,
            Target::Parameter,
            Target::Filter,
            Target::RlsIntent,
        ] {
            let items: &[Value] = match object.get(target.section()) {
                None => &[],
                Some(Value::Array(items)) => items,
                Some(_) => {
                    return Err(format!(
                        "semantic model {} must be a list",
                        target.section()
                    ));
                }
            };
            sections[target.index()] = items
                .iter()
                .map(|item| target.parse_item(item))
                .collect::<Result<_, _>>()?;
        }
        let model = SemanticModel {
            name,
            description,
            sections,
        };
        model.validate()?;
        Ok(model)
    }

    pub fn section(&self, target: Target) -> &[Value] {
        &self.sections[target.index()]
    }

    pub fn to_value(&self) -> Value {
        let section = |target: Target| Value::Array(self.section(target).to_vec());
        ordered(vec![
            ("schema_version", string(MODEL_SCHEMA_VERSION)),
            ("name", string(self.name.clone())),
            ("entities", section(Target::Entity)),
            ("relationships", section(Target::Relationship)),
            ("metrics", section(Target::Metric)),
            ("parameters", section(Target::Parameter)),
            ("filters", section(Target::Filter)),
            ("rls_intents", section(Target::RlsIntent)),
            ("description", string(self.description.clone())),
        ])
    }

    pub fn validate(&self) -> Result<(), String> {
        if self.name.is_empty() {
            return Err("SemanticModel.name is required".to_owned());
        }
        for target in Target::ALL {
            let mut seen = HashSet::with_capacity(self.section(target).len());
            for item in self.section(target) {
                let name = text(item, "name");
                if !seen.insert(name) {
                    return Err(format!(
                        "duplicate {} name: {}",
                        target.label(),
                        py_str(name)
                    ));
                }
            }
        }
        let entity_fields: HashMap<&str, HashSet<&str>> = self
            .section(Target::Entity)
            .iter()
            .map(|entity| {
                let fields: HashSet<&str> = entity["fields"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|field| text(field, "name"))
                    .collect();
                (text(entity, "name"), fields)
            })
            .collect();
        for relationship in self.section(Target::Relationship) {
            let name = py_str(text(relationship, "name"));
            for (side, key) in [("from_entity", "from_entity"), ("to_entity", "to_entity")] {
                let entity = text(relationship, key);
                if !entity_fields.contains_key(entity) {
                    return Err(format!(
                        "relationship {name}: unknown {side} {}",
                        py_str(entity)
                    ));
                }
            }
            for (side, entity_key, fields_key) in [
                ("from_field", "from_entity", "from_fields"),
                ("to_field", "to_entity", "to_fields"),
            ] {
                let entity = text(relationship, entity_key);
                if let Some(known) = entity_fields.get(entity)
                    && !known.is_empty()
                {
                    for field in relationship[fields_key]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(Value::as_str)
                    {
                        if !known.contains(field) {
                            return Err(format!(
                                "relationship {name}: unknown {side} {entity}.{field}"
                            ));
                        }
                    }
                }
            }
            if text(relationship, "join_key_mode") == "date_part" {
                self.check_date_part_endpoints(relationship, &name)?;
            }
        }
        for rls in self.section(Target::RlsIntent) {
            let entity = text(rls, "entity");
            if !entity_fields.contains_key(entity) {
                return Err(format!(
                    "rls_intent {}: unknown entity {}",
                    py_str(text(rls, "name")),
                    py_str(entity)
                ));
            }
        }
        self.validate_expression_references()
    }

    fn check_date_part_endpoints(&self, relationship: &Value, name: &str) -> Result<(), String> {
        for (entity_key, fields_key) in [("from_entity", "from_fields"), ("to_entity", "to_fields")]
        {
            let entity = text(relationship, entity_key);
            let field = relationship[fields_key][0].as_str().unwrap_or("");
            let physical_temporal = self
                .section(Target::Entity)
                .iter()
                .find(|item| text(item, "name") == entity)
                .and_then(|item| item["fields"].as_array())
                .and_then(|fields| fields.iter().find(|item| text(item, "name") == field))
                .is_some_and(|item| {
                    item["expression"].is_null()
                        && TEMPORAL_KEY_TYPES.contains(&text(item, "data_type"))
                });
            if !physical_temporal {
                return Err(format!(
                    "relationship {name}: date_part requires physical date or datetime endpoints, got {entity}.{field}"
                ));
            }
        }
        Ok(())
    }

    fn validate_expression_references(&self) -> Result<(), String> {
        let scope = ReferenceScope::new(self);
        for metric in self.section(Target::Metric) {
            let name = py_str(text(metric, "name"));
            let entity = text(metric, "entity");
            if !entity.is_empty() && !scope.entity_fields.contains_key(entity) {
                return Err(format!("metric {name}: unknown entity {}", py_str(entity)));
            }
            let context = format!("metric {name}");
            check_opaque_scope(&metric["expression"], &context, true)?;
            scope.check(&metric["expression"], &context)?;
        }
        for entity in self.section(Target::Entity) {
            for field in entity["fields"].as_array().into_iter().flatten() {
                let expression = &field["expression"];
                if expression.is_null() {
                    continue;
                }
                let context = format!("field {}.{}", text(entity, "name"), text(field, "name"));
                check_opaque_scope(expression, &context, true)?;
                scope.check(expression, &context)?;
            }
        }
        for parameter in self.section(Target::Parameter) {
            let expression = &parameter["expression"];
            if expression.is_null() {
                continue;
            }
            let context = format!("parameter {}", py_str(text(parameter, "name")));
            check_opaque_scope(expression, &context, false)?;
            scope.check(expression, &context)?;
        }
        for filter in self.section(Target::Filter) {
            let context = format!("filter {}", py_str(text(filter, "name")));
            check_opaque_scope(&filter["target"], &context, false)?;
            scope.check(&filter["target"], &context)?;
        }
        for rls in self.section(Target::RlsIntent) {
            let context = format!("rls_intent {}", py_str(text(rls, "name")));
            check_opaque_scope(&rls["expression"], &context, false)?;
            scope.check(&rls["expression"], &context)?;
        }
        Ok(())
    }
}

pub fn children(expression: &Value) -> &[Value] {
    expression
        .get("children")
        .and_then(Value::as_array)
        .map_or(&[], Vec::as_slice)
}

pub fn walk(root: &Value) -> impl Iterator<Item = &Value> {
    let mut stack = vec![root];
    std::iter::from_fn(move || {
        let node = stack.pop()?;
        stack.extend(children(node).iter().rev());
        Some(node)
    })
}

fn check_opaque_scope(expression: &Value, context: &str, allow_root: bool) -> Result<(), String> {
    let opaque = walk(expression)
        .filter(|node| text(node, "kind") == "opaque")
        .count();
    if opaque == 0 || (allow_root && text(expression, "kind") == "opaque" && opaque == 1) {
        return Ok(());
    }
    Err(format!(
        "{context}: opaque DAX is only allowed as a whole metric or field expression"
    ))
}

struct ReferenceScope<'a> {
    entity_fields: HashMap<&'a str, HashSet<&'a str>>,
    all_fields: HashSet<&'a str>,
    measures: HashSet<&'a str>,
    parameters: HashSet<&'a str>,
    set_parameters: HashMap<&'a str, &'a Value>,
}

impl<'a> ReferenceScope<'a> {
    fn new(model: &'a SemanticModel) -> Self {
        let mut entity_fields = HashMap::new();
        let mut all_fields = HashSet::new();
        for entity in model.section(Target::Entity) {
            let fields: HashSet<&str> = entity["fields"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|field| text(field, "name"))
                .collect();
            all_fields.extend(fields.iter().copied());
            entity_fields.insert(text(entity, "name"), fields);
        }
        let parameters = model.section(Target::Parameter);
        Self {
            entity_fields,
            all_fields,
            measures: model
                .section(Target::Metric)
                .iter()
                .map(|metric| text(metric, "name"))
                .collect(),
            parameters: parameters
                .iter()
                .map(|parameter| text(parameter, "name"))
                .collect(),
            set_parameters: parameters
                .iter()
                .filter(|parameter| parameter["is_set"] == Value::Bool(true))
                .map(|parameter| (text(parameter, "name"), parameter))
                .collect(),
        }
    }

    fn check(&self, expression: &Value, context: &str) -> Result<(), String> {
        for node in walk(expression) {
            let name = text(node, "name");
            let entity = text(node, "entity");
            match text(node, "kind") {
                "field_ref" if !entity.is_empty() => match self.entity_fields.get(entity) {
                    None => {
                        return Err(format!(
                            "{context}: references unknown entity {}",
                            py_str(entity)
                        ));
                    }
                    Some(fields) if !fields.contains(name) => {
                        return Err(format!(
                            "{context}: references unknown field {entity}.{name}"
                        ));
                    }
                    Some(_) => {}
                },
                "lookup_map" if !self.all_fields.contains(name) => {
                    return Err(format!(
                        "{context}: references unknown field {}",
                        py_str(name)
                    ));
                }
                "set_membership" => self.check_set_membership(node, name, entity, context)?,
                "measure_ref" if !self.measures.contains(name) => {
                    return Err(format!(
                        "{context}: references unknown measure {}",
                        py_str(name)
                    ));
                }
                "parameter_ref" if !self.parameters.contains(name) => {
                    return Err(format!(
                        "{context}: references unknown parameter {}",
                        py_str(name)
                    ));
                }
                _ => {}
            }
        }
        Ok(())
    }

    fn check_set_membership(
        &self,
        node: &Value,
        name: &str,
        entity: &str,
        context: &str,
    ) -> Result<(), String> {
        if !self.parameters.contains(name) {
            return Err(format!(
                "{context}: references unknown set parameter {}",
                py_str(name)
            ));
        }
        if !self.all_fields.contains(entity) {
            return Err(format!(
                "{context}: references unknown set field {}",
                py_str(entity)
            ));
        }
        let Some(parameter) = self.set_parameters.get(name) else {
            return Err(format!(
                "{context}: set_membership {} does not reference a set parameter (is_set=True)",
                py_str(name)
            ));
        };
        let snapshot = &node["value"];
        let default = &parameter["default_value"];
        let tuple = |value: &Value| {
            value
                .as_array()
                .map_or_else(|| "None".to_owned(), |items| py_tuple(items))
        };
        if snapshot.is_null() != default.is_null() {
            return Err(format!(
                "{context}: set_membership {name_repr} selection snapshot disagrees with set parameter {name_repr} default (snapshot={}, default={})",
                tuple(snapshot),
                tuple(default),
                name_repr = py_str(name)
            ));
        }
        if !snapshot.is_null() && !values_equal(snapshot, default, Equality::Python) {
            return Err(format!(
                "{context}: set_membership value snapshot {} diverges from set parameter {} default {}",
                tuple(snapshot),
                py_str(name),
                tuple(default)
            ));
        }
        Ok(())
    }
}

pub fn opaque_dax_body(item: Option<&Value>) -> Option<&str> {
    let expression = item?.get("expression")?;
    if text(expression, "kind") != "opaque" {
        return None;
    }
    expression.get("value")?.as_str()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn the_shared_expression_contract_matches_the_server() {
        let contract: Value =
            serde_json::from_str(include_str!("../tests/fixtures/expression_contract.json"))
                .unwrap();
        for (key, names) in [
            ("agg_funcs", AGG_FUNCS),
            ("binary_ops", BINARY_OPS),
            ("data_types", DATA_TYPES),
            ("kinds", EXPRESSION_KINDS),
            ("lod_names", LOD_NAMES),
            ("scalar_funcs", SCALAR_FUNCS),
            ("unary_ops", UNARY_OPS),
            ("window_funcs", WINDOW_FUNCS),
        ] {
            assert_eq!(contract[key], json!(names), "{key}");
        }
        for example in contract["accepted"].as_array().unwrap() {
            assert!(parse_expression(example).is_ok(), "{example}");
        }
        for example in contract["rejected"].as_array().unwrap() {
            assert!(parse_expression(example).is_err(), "{example}");
        }
    }
}
