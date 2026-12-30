use serde_json::{Map, Value};
use std::collections::{HashMap, HashSet};
use std::time::Instant;

pub const PROTOCOL: &str = "dataviz.dax_query_generator.v1";
pub const MAX_INPUT_BYTES: usize = 16 * 1024 * 1024;
pub const MAX_OUTPUT_BYTES: usize = 16 * 1024 * 1024;
pub const MAX_JSON_DEPTH: usize = 200;
pub const MAX_JSON_NODES: usize = 1_500_000;
pub const MAX_STRING: usize = 4 * 1024 * 1024;
pub const MAX_EXPR_DEPTH: usize = 64;
pub const MAX_EXPR_NODES: usize = 200_000;
pub const MAX_SCALAR_NODES: usize = 262_144;
pub const MAX_ITEMS: usize = 65_536;
pub const MAX_INT_DIGITS: usize = 4_300;
pub const WORK_BUDGET: u64 = 10_000_000;

#[derive(Debug)]
pub enum Fail {
    Reject(&'static str),
}

pub type Res<T> = Result<T, Fail>;

pub fn reject<T>(code: &'static str) -> Res<T> {
    Err(Fail::Reject(code))
}

pub struct Work {
    remaining: u64,
    deadline: Instant,
    ticks: u32,
}

impl Work {
    pub fn new(budget: u64, deadline: Instant) -> Self {
        Self {
            remaining: budget,
            deadline,
            ticks: 0,
        }
    }

    pub fn tick(&mut self) -> Res<()> {
        if self.remaining == 0 {
            return reject("work_budget");
        }
        self.remaining -= 1;
        self.ticks = self.ticks.wrapping_add(1);
        if self.ticks.is_multiple_of(256) && Instant::now() > self.deadline {
            return reject("deadline");
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NonFinite {
    Nan,
    Inf,
    NegInf,
}

impl NonFinite {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Nan => "nan",
            Self::Inf => "inf",
            Self::NegInf => "-inf",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Scalar {
    Null,
    Bool(bool),
    Int(String),
    Float(f64),
    NonFinite(NonFinite),
    Str(String),
}

pub use dataviz_pycompat::float_repr as python_repr_f64;

#[derive(Clone, Debug)]
pub struct Expr {
    pub kind: String,
    pub value: Scalar,
    pub name: String,
    pub entity: String,
    pub op: String,
    pub children: Vec<Expr>,
}

#[derive(Clone, Debug)]
pub struct Predicate {
    pub op: String,
    pub expression: Expr,
    pub values: Vec<Scalar>,
}

#[derive(Clone, Debug)]
pub struct Forecast {
    pub time_field: String,
    pub period: String,
    pub ignore_last: i64,
}

#[derive(Clone, Debug)]
pub struct Query {
    pub from_datasource: String,
    pub select: Vec<Option<Expr>>,
    pub group_by: Vec<Expr>,
    pub filters: Vec<Predicate>,
}

#[derive(Clone, Debug)]
pub struct Visual {
    pub name: String,
    pub data_roles: Vec<(String, String)>,
    pub forecast: Option<Forecast>,
    pub query: Option<Query>,
}

pub struct Request {
    pub visuals: Vec<Visual>,
    pub known_measures: HashSet<String>,
    pub case_surrogates: HashMap<(String, String), String>,
}

fn validate_int_text(raw: &str) -> Res<String> {
    if raw == "-0" {
        return reject("invalid_int_encoding");
    }
    let digits = raw.strip_prefix('-').unwrap_or(raw);
    if digits.is_empty()
        || digits.len() > MAX_INT_DIGITS
        || !digits.bytes().all(|b| b.is_ascii_digit())
        || (digits.len() > 1 && digits.starts_with('0'))
    {
        return reject("invalid_int_encoding");
    }
    Ok(raw.to_owned())
}

fn parse_scalar(value: &Value, nodes: &mut usize, work: &mut Work) -> Res<Scalar> {
    work.tick()?;
    *nodes += 1;
    if *nodes > MAX_SCALAR_NODES {
        return reject("scalar_node_budget");
    }
    let Some(pair) = value.as_array() else {
        return reject("invalid_tagged_scalar");
    };
    if pair.len() != 2 {
        return reject("invalid_tagged_scalar");
    }
    let Some(tag) = pair[0].as_str() else {
        return reject("invalid_scalar_tag");
    };
    let payload = &pair[1];
    match tag {
        "null" if payload.is_null() => Ok(Scalar::Null),
        "bool" => payload
            .as_bool()
            .map(Scalar::Bool)
            .ok_or(Fail::Reject("invalid_bool_scalar")),
        "int" => {
            let raw = payload.as_str().ok_or(Fail::Reject("invalid_int_scalar"))?;
            Ok(Scalar::Int(validate_int_text(raw)?))
        }
        "float" => {
            let num = payload
                .as_f64()
                .ok_or(Fail::Reject("invalid_float_scalar"))?;
            if !num.is_finite() {
                return reject("nonfinite_float_scalar");
            }
            Ok(Scalar::Float(num))
        }
        "nonfinite" => match payload.as_str() {
            Some("nan") => Ok(Scalar::NonFinite(NonFinite::Nan)),
            Some("inf") => Ok(Scalar::NonFinite(NonFinite::Inf)),
            Some("-inf") => Ok(Scalar::NonFinite(NonFinite::NegInf)),
            _ => reject("invalid_nonfinite_scalar"),
        },
        "str" => payload
            .as_str()
            .map(|s| Scalar::Str(s.to_owned()))
            .ok_or(Fail::Reject("invalid_str_scalar")),
        _ => reject("unknown_scalar_tag"),
    }
}

pub fn expect_str(map: &Map<String, Value>, key: &str) -> Res<String> {
    map.get(key)
        .and_then(Value::as_str)
        .map(str::to_owned)
        .ok_or(Fail::Reject("invalid_request_field"))
}

fn parse_expr(
    root: &Value,
    expr_nodes: &mut usize,
    scalar_nodes: &mut usize,
    work: &mut Work,
) -> Res<Expr> {
    enum Step<'a> {
        Enter(&'a Value, usize),
        Build {
            kind: String,
            value: Scalar,
            name: String,
            entity: String,
            op: String,
            count: usize,
        },
    }

    let mut stack = vec![Step::Enter(root, 1)];
    let mut out: Vec<Expr> = Vec::new();

    while let Some(step) = stack.pop() {
        work.tick()?;
        match step {
            Step::Enter(val, depth) => {
                *expr_nodes += 1;
                if depth > MAX_EXPR_DEPTH {
                    return reject("expr_depth_budget");
                }
                if *expr_nodes > MAX_EXPR_NODES {
                    return reject("expr_node_budget");
                }
                let Value::Object(map) = val else {
                    return reject("invalid_expression_node");
                };
                if map.len() != 6 {
                    return reject("invalid_expression_node");
                }
                let kind = expect_str(map, "kind")?;
                let name = expect_str(map, "name")?;
                let entity = expect_str(map, "entity")?;
                let op = expect_str(map, "op")?;
                let raw_value = map
                    .get("value")
                    .ok_or(Fail::Reject("invalid_expression_node"))?;
                let value = parse_scalar(raw_value, scalar_nodes, work)?;
                let children = map
                    .get("children")
                    .and_then(Value::as_array)
                    .ok_or(Fail::Reject("invalid_expression_node"))?;
                if children.len() > MAX_ITEMS {
                    return reject("collection_budget");
                }
                let count = children.len();
                stack.push(Step::Build {
                    kind,
                    value,
                    name,
                    entity,
                    op,
                    count,
                });
                for child in children.iter().rev() {
                    stack.push(Step::Enter(child, depth + 1));
                }
            }
            Step::Build {
                kind,
                value,
                name,
                entity,
                op,
                count,
            } => {
                let start = out.len().saturating_sub(count);
                let children = out.split_off(start);
                out.push(Expr {
                    kind,
                    value,
                    name,
                    entity,
                    op,
                    children,
                });
            }
        }
    }
    out.pop().ok_or(Fail::Reject("invalid_expression_node"))
}

fn parse_data_roles(val: &Value, work: &mut Work) -> Res<Vec<(String, String)>> {
    let Some(map) = val.as_object() else {
        return reject("invalid_data_roles");
    };
    if map.len() > MAX_ITEMS {
        return reject("collection_budget");
    }
    let mut roles = Vec::with_capacity(map.len());
    for (k, v) in map {
        work.tick()?;
        let Some(s) = v.as_str() else {
            return reject("invalid_data_roles");
        };
        roles.push((k.clone(), s.to_owned()));
    }
    Ok(roles)
}

fn parse_forecast(val: &Value, work: &mut Work) -> Res<Option<Forecast>> {
    work.tick()?;
    if val.is_null() {
        return Ok(None);
    }
    let Some(map) = val.as_object() else {
        return reject("invalid_forecast");
    };
    if map.len() != 3 {
        return reject("invalid_forecast");
    }
    let time_field = expect_str(map, "time_field")?;
    let period = expect_str(map, "period")?;
    let ignore_last = map
        .get("ignore_last")
        .and_then(Value::as_i64)
        .ok_or(Fail::Reject("invalid_forecast"))?;
    Ok(Some(Forecast {
        time_field,
        period,
        ignore_last,
    }))
}

fn parse_predicate(
    val: &Value,
    expr_nodes: &mut usize,
    scalar_nodes: &mut usize,
    work: &mut Work,
) -> Res<Predicate> {
    work.tick()?;
    let Some(map) = val.as_object() else {
        return reject("invalid_predicate");
    };
    if map.len() != 3 {
        return reject("invalid_predicate");
    }
    let op = expect_str(map, "op")?;
    let raw_expr = map
        .get("expression")
        .ok_or(Fail::Reject("invalid_predicate"))?;
    let expression = parse_expr(raw_expr, expr_nodes, scalar_nodes, work)?;
    let raw_values = map
        .get("values")
        .and_then(Value::as_array)
        .ok_or(Fail::Reject("invalid_predicate"))?;
    if raw_values.len() > MAX_ITEMS {
        return reject("collection_budget");
    }
    let mut values = Vec::with_capacity(raw_values.len());
    for item in raw_values {
        values.push(parse_scalar(item, scalar_nodes, work)?);
    }
    Ok(Predicate {
        op,
        expression,
        values,
    })
}

fn parse_query(
    val: &Value,
    expr_nodes: &mut usize,
    scalar_nodes: &mut usize,
    work: &mut Work,
) -> Res<Option<Query>> {
    work.tick()?;
    if val.is_null() {
        return Ok(None);
    }
    let Some(map) = val.as_object() else {
        return reject("invalid_query");
    };
    if map.len() != 4 {
        return reject("invalid_query");
    }
    let from_datasource = expect_str(map, "from_datasource")?;
    let raw_select = map
        .get("select")
        .and_then(Value::as_array)
        .ok_or(Fail::Reject("invalid_query"))?;
    if raw_select.len() > MAX_ITEMS {
        return reject("collection_budget");
    }
    let mut select = Vec::with_capacity(raw_select.len());
    for item in raw_select {
        if item.is_null() {
            select.push(None);
        } else {
            select.push(Some(parse_expr(item, expr_nodes, scalar_nodes, work)?));
        }
    }
    let raw_group_by = map
        .get("group_by")
        .and_then(Value::as_array)
        .ok_or(Fail::Reject("invalid_query"))?;
    if raw_group_by.len() > MAX_ITEMS {
        return reject("collection_budget");
    }
    let mut group_by = Vec::with_capacity(raw_group_by.len());
    for item in raw_group_by {
        group_by.push(parse_expr(item, expr_nodes, scalar_nodes, work)?);
    }
    let raw_filters = map
        .get("filters")
        .and_then(Value::as_array)
        .ok_or(Fail::Reject("invalid_query"))?;
    if raw_filters.len() > MAX_ITEMS {
        return reject("collection_budget");
    }
    let mut filters = Vec::with_capacity(raw_filters.len());
    for item in raw_filters {
        filters.push(parse_predicate(item, expr_nodes, scalar_nodes, work)?);
    }
    Ok(Some(Query {
        from_datasource,
        select,
        group_by,
        filters,
    }))
}

pub fn parse_visual(
    val: &Value,
    expr_nodes: &mut usize,
    scalar_nodes: &mut usize,
    work: &mut Work,
) -> Res<Visual> {
    work.tick()?;
    let Some(map) = val.as_object() else {
        return reject("invalid_visual");
    };
    if map.len() != 4 {
        return reject("invalid_visual");
    }
    let name = expect_str(map, "name")?;
    let raw_roles = map
        .get("data_roles")
        .ok_or(Fail::Reject("invalid_visual"))?;
    let data_roles = parse_data_roles(raw_roles, work)?;
    let raw_forecast = map.get("forecast").ok_or(Fail::Reject("invalid_visual"))?;
    let forecast = parse_forecast(raw_forecast, work)?;
    let raw_query = map.get("query").ok_or(Fail::Reject("invalid_visual"))?;
    let query = parse_query(raw_query, expr_nodes, scalar_nodes, work)?;
    Ok(Visual {
        name,
        data_roles,
        forecast,
        query,
    })
}

pub fn parse_case_surrogates(
    val: &Value,
    work: &mut Work,
) -> Res<HashMap<(String, String), String>> {
    let Some(items) = val.as_array() else {
        return reject("invalid_case_surrogates");
    };
    if items.len() > MAX_ITEMS {
        return reject("collection_budget");
    }
    let mut out = HashMap::with_capacity(items.len());
    for item in items {
        work.tick()?;
        let Some(triple) = item.as_array() else {
            return reject("invalid_case_surrogates");
        };
        if triple.len() != 3 {
            return reject("invalid_case_surrogates");
        }
        let Some(entity) = triple[0].as_str() else {
            return reject("invalid_case_surrogates");
        };
        let Some(field) = triple[1].as_str() else {
            return reject("invalid_case_surrogates");
        };
        let Some(surrogate) = triple[2].as_str() else {
            return reject("invalid_case_surrogates");
        };
        let key = (entity.to_owned(), field.to_owned());
        if out.contains_key(&key) {
            return reject("duplicate_case_surrogate");
        }
        out.insert(key, surrogate.to_owned());
    }
    Ok(out)
}

pub fn parse_request(root: Value, expected_protocol: &str, work: &mut Work) -> Res<Request> {
    let Value::Object(obj) = root else {
        return reject("request_must_be_object");
    };
    if obj.len() != 4 {
        return reject("invalid_request_shape");
    }
    if obj.get("protocol").and_then(Value::as_str) != Some(expected_protocol) {
        return reject("protocol_mismatch");
    }
    let raw_visuals = obj
        .get("visuals")
        .and_then(Value::as_array)
        .ok_or(Fail::Reject("invalid_visuals"))?;
    if raw_visuals.len() > MAX_ITEMS {
        return reject("collection_budget");
    }
    let raw_metrics = obj
        .get("metrics")
        .and_then(Value::as_array)
        .ok_or(Fail::Reject("invalid_metrics"))?;
    if raw_metrics.len() > MAX_ITEMS {
        return reject("collection_budget");
    }
    let raw_surrogates = obj
        .get("case_surrogates")
        .ok_or(Fail::Reject("invalid_case_surrogates"))?;
    let case_surrogates = parse_case_surrogates(raw_surrogates, work)?;

    let mut known_measures = HashSet::with_capacity(raw_metrics.len());
    for item in raw_metrics {
        work.tick()?;
        let Some(name) = item.as_str() else {
            return reject("invalid_metrics");
        };
        known_measures.insert(name.to_owned());
    }

    let mut expr_nodes = 0usize;
    let mut scalar_nodes = 0usize;
    let mut visuals = Vec::with_capacity(raw_visuals.len());
    for item in raw_visuals {
        visuals.push(parse_visual(
            item,
            &mut expr_nodes,
            &mut scalar_nodes,
            work,
        )?);
    }

    Ok(Request {
        visuals,
        known_measures,
        case_surrogates,
    })
}
