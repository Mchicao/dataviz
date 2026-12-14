mod postgres;

use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, BTreeSet};

pub const MAX_INPUT: usize = 1_048_576;
pub const MAX_OUTPUT: usize = 1_048_576;
const MAX_SCALAR: usize = 16_384;
const MAX_VISITS: usize = 4096;
const MAX_DEPTH: usize = 32;

type Result<T> = std::result::Result<T, &'static str>;

fn object(value: &Value) -> Result<&Map<String, Value>> {
    value.as_object().ok_or("invalid")
}

fn text<'a>(value: &'a Value, key: &str) -> Result<&'a str> {
    value.get(key).and_then(Value::as_str).ok_or("invalid")
}

fn array<'a>(value: &'a Value, key: &str, max: usize) -> Result<&'a Vec<Value>> {
    let items = value.get(key).and_then(Value::as_array).ok_or("invalid")?;
    if items.len() > max {
        return Err("bounds");
    }
    Ok(items)
}

fn identifier(name: &str) -> Result<String> {
    if name.is_empty() || name.len() > MAX_SCALAR || name.contains('\0') {
        return Err("invalid");
    }
    Ok(format!("\"{}\"", name.replace('"', "\"\"")))
}

fn scalar(value: &Value) -> Result<Value> {
    let map = object(value)?;
    let kind = text(value, "type")?;
    if kind == "null" {
        return if map.len() == 1 {
            Ok(value.clone())
        } else {
            Err("invalid")
        };
    }
    if map.len() != 2 {
        return Err("invalid");
    }
    if kind == "bool" {
        return if value["value"].is_boolean() {
            Ok(value.clone())
        } else {
            Err("invalid")
        };
    }
    let raw = text(value, "value")?;
    if raw.len() > MAX_SCALAR {
        return Err("bounds");
    }
    match kind {
        "int" => {
            raw.parse::<i128>().map_err(|_| "invalid")?;
        }
        "float" => {
            if !raw.parse::<f64>().map_err(|_| "invalid")?.is_finite() {
                return Err("invalid");
            }
        }
        "decimal" => {
            if raw.is_empty()
                || raw.len() > 256
                || !raw
                    .bytes()
                    .all(|b| b.is_ascii_digit() || b"+-.eE".contains(&b))
                || !raw.bytes().any(|b| b.is_ascii_digit())
            {
                return Err("invalid");
            }
            if !raw.parse::<f64>().map_err(|_| "invalid")?.is_finite() {
                return Err("invalid");
            }
        }
        "string" => {}
        "date" | "datetime" | "time" => {
            if raw.is_empty()
                || raw.len() > 64
                || !raw
                    .bytes()
                    .all(|b| b.is_ascii_digit() || b"-+:T.Z".contains(&b))
            {
                return Err("invalid");
            }
        }
        _ => return Err("invalid"),
    }
    Ok(value.clone())
}

fn bounded(value: &Value) -> Result<()> {
    let mut pending = vec![(value, 0)];
    let mut visits = 0;
    while let Some((node, depth)) = pending.pop() {
        visits += 1;
        if visits > 65_536 || depth > 112 {
            return Err("bounds");
        }
        match node {
            Value::String(raw) if raw.len() > MAX_SCALAR => return Err("bounds"),
            Value::Array(items) => pending.extend(items.iter().map(|item| (item, depth + 1))),
            Value::Object(items) => {
                if items.keys().any(|key| key.len() > MAX_SCALAR) {
                    return Err("bounds");
                }
                pending.extend(items.values().map(|item| (item, depth + 1)));
            }
            _ => {}
        }
    }
    Ok(())
}

struct Compiler<'a> {
    fields: &'a Map<String, Value>,
    metrics: &'a Map<String, Value>,
    dataset: &'a str,
    params: Vec<Value>,
    visits: usize,
    generated: usize,
}

struct Compiled {
    sql: String,
    aggregate: bool,
    row_fields: BTreeSet<String>,
}

impl Compiler<'_> {
    fn parameter(&mut self, value: &Value) -> Result<Value> {
        let estimate = value
            .get("value")
            .and_then(Value::as_str)
            .map_or(0, str::len)
            .checked_mul(6)
            .and_then(|bytes| bytes.checked_add(64))
            .ok_or("bounds")?;
        self.generated = self.generated.checked_add(estimate).ok_or("bounds")?;
        if self.generated > MAX_OUTPUT {
            return Err("bounds");
        }
        scalar(value)
    }

    fn field(&self, node: &Value) -> Result<String> {
        let name = text(node, "name")?;
        let entity = text(node, "entity")?;
        if (!entity.is_empty() && entity != self.dataset) || !self.fields.contains_key(name) {
            return Err("unsupported");
        }
        identifier(name)
    }

    fn expression(
        &mut self,
        node: &Value,
        depth: usize,
        active: &mut BTreeSet<String>,
    ) -> Result<Compiled> {
        self.visits += 1;
        if depth > MAX_DEPTH || self.visits > MAX_VISITS {
            return Err("bounds");
        }
        let children = array(node, "children", 2)?;
        let kind = text(node, "kind")?;
        let mut result = Compiled {
            sql: String::new(),
            aggregate: false,
            row_fields: BTreeSet::new(),
        };
        match kind {
            "literal" if children.is_empty() => {
                let value = self.parameter(&node["value"])?;
                if text(&value, "type")? == "null" {
                    result.sql = "NULL".into();
                } else {
                    self.params.push(value);
                    result.sql = "?".into();
                }
            }
            "field_ref" if children.is_empty() => {
                result.sql = self.field(node)?;
                result.row_fields.insert(text(node, "name")?.to_owned());
            }
            "measure_ref" if children.is_empty() => {
                let name = text(node, "name")?;
                if !active.insert(name.to_owned()) {
                    return Err("unsupported");
                }
                let metric = self.metrics.get(name).ok_or("unsupported")?;
                result = self.expression(metric, depth + 1, active)?;
                active.remove(name);
            }
            "agg" if (1..=2).contains(&children.len()) => {
                let name = text(node, "name")?;
                if !["sum", "avg", "count", "min", "max", "count_distinct"].contains(&name) {
                    return Err("unsupported");
                }
                let inner = self.expression(&children[0], depth + 1, active)?;
                if inner.aggregate {
                    return Err("unsupported");
                }
                result.sql = if name == "count_distinct" {
                    format!("COUNT(DISTINCT ({}))", inner.sql)
                } else {
                    format!("{}({})", name.to_uppercase(), inner.sql)
                };
                if children.len() == 2 {
                    let predicate = self.expression(&children[1], depth + 1, active)?;
                    if predicate.aggregate {
                        return Err("unsupported");
                    }
                    result.sql += &format!(" FILTER (WHERE {})", predicate.sql);
                }
                result.aggregate = true;
            }
            "binary" if children.len() == 2 => {
                let op = text(node, "op")?;
                if ![
                    "add", "sub", "mul", "div", "mod", "eq", "ne", "gt", "ge", "lt", "le",
                ]
                .contains(&op)
                {
                    return Err("unsupported");
                }
                let left = self.expression(&children[0], depth + 1, active)?;
                let right = self.expression(&children[1], depth + 1, active)?;
                let (l, r) = (&left.sql, &right.sql);
                result.sql = match op {
                    "div" => format!("({l}) / NULLIF(({r}), 0)"),
                    "mod" => format!("({l}) % NULLIF(({r}), 0)"),
                    _ => {
                        let symbol = match op {
                            "add" => "+",
                            "sub" => "-",
                            "mul" => "*",
                            "eq" => "IS NOT DISTINCT FROM",
                            "ne" => "IS DISTINCT FROM",
                            "gt" => ">",
                            "ge" => ">=",
                            "lt" => "<",
                            "le" => "<=",
                            _ => return Err("unsupported"),
                        };
                        format!("({l}) {symbol} ({r})")
                    }
                };
                result.aggregate = left.aggregate || right.aggregate;
                result.row_fields.extend(left.row_fields);
                result.row_fields.extend(right.row_fields);
            }
            _ => return Err("unsupported"),
        }
        self.generated = self
            .generated
            .checked_add(result.sql.len())
            .ok_or("bounds")?;
        if self.generated > MAX_OUTPUT {
            return Err("bounds");
        }
        Ok(result)
    }

    fn filter(&mut self, predicate: &Value) -> Result<String> {
        let expression = &predicate["expression"];
        if text(expression, "kind")? != "field_ref" || !array(expression, "children", 0)?.is_empty()
        {
            return Err("unsupported");
        }
        let target = self.field(expression)?;
        let field_type = self.fields[text(expression, "name")?]
            .as_str()
            .ok_or("invalid")?;
        let op = text(predicate, "op")?;
        let operands = array(predicate, "values", 4096)?;
        let estimate = (target.len() + 64)
            .checked_mul(operands.len().max(1))
            .ok_or("bounds")?;
        self.generated = self.generated.checked_add(estimate).ok_or("bounds")?;
        if self.generated > MAX_OUTPUT {
            return Err("bounds");
        }
        let expected = match op {
            "is_null" | "is_not_null" => 0,
            "between" => 2,
            "in" | "not_in" => operands.len(),
            _ => 1,
        };
        if operands.len() != expected {
            return Err("invalid");
        }
        let mut values = Vec::new();
        for operand in operands {
            self.visits += 1;
            if self.visits > MAX_VISITS {
                return Err("bounds");
            }
            let mut value = self.parameter(operand)?;
            let kind = text(&value, "type")?;
            if kind != "null" {
                if (field_type == "boolean") != (kind == "bool") {
                    return Err("unsupported");
                }
                if field_type == "decimal" && kind == "float" {
                    value["type"] = json!("decimal");
                } else if field_type == "date" && kind == "string" {
                    value["type"] = json!("date");
                }
                scalar(&value)?;
            }
            values.push(value);
        }
        let sql = match op {
            "is_null" => format!("({target}) IS NULL"),
            "is_not_null" => format!("({target}) IS NOT NULL"),
            "eq" => format!("({target}) IS NOT DISTINCT FROM ?"),
            "ne" => format!("({target}) IS DISTINCT FROM ?"),
            "in" | "not_in" => {
                if values.is_empty() {
                    return Ok(if op == "in" { "FALSE" } else { "TRUE" }.into());
                }
                let parts: Vec<_> = values
                    .iter()
                    .map(|_| {
                        let part = format!("({target}) IS NOT DISTINCT FROM ?");
                        if op == "in" {
                            part
                        } else {
                            format!("NOT ({part})")
                        }
                    })
                    .collect();
                format!(
                    "({})",
                    parts.join(if op == "in" { " OR " } else { " AND " })
                )
            }
            "between" => format!("({target}) BETWEEN ? AND ?"),
            _ => {
                let symbol = match op {
                    "gt" => ">",
                    "ge" | "gte" => ">=",
                    "lt" => "<",
                    "le" | "lte" => "<=",
                    _ => return Err("unsupported"),
                };
                format!("({target}) {symbol} ?")
            }
        };
        self.params.extend(values);
        Ok(sql)
    }
}

fn compile(request: &Value) -> Result<Value> {
    bounded(request)?;
    if request["protocol"] != 1 {
        return Err("invalid");
    }
    let query = &request["query"];
    if !object(&query["parameters"])?.is_empty() || !array(query, "selections", 0)?.is_empty() {
        return Err("unsupported");
    }
    let fields = object(&request["fields"])?;
    let metrics = object(&request["metrics"])?;
    if fields.len() > 2048 || metrics.len() > 512 {
        return Err("bounds");
    }
    if fields
        .keys()
        .any(|name| ["file_row_number", "__snapshot_row"].contains(&name.as_str()))
    {
        return Err("unsupported");
    }
    let mut compiler = Compiler {
        fields,
        metrics,
        dataset: text(request, "dataset_name")?,
        params: vec![],
        visits: 0,
        generated: 0,
    };
    let groups = array(query, "group_by", 256)?;
    let mut group_names = BTreeSet::new();
    let mut group_sql = Vec::new();
    for group in groups {
        if text(group, "kind")? != "field_ref" || !text(group, "entity")?.is_empty() {
            return Err("unsupported");
        }
        group_sql.push(compiler.field(group)?);
        group_names.insert(text(group, "name")?.to_owned());
    }
    let selected = array(query, "select", 256)?;
    if selected.is_empty() {
        return Err("unsupported");
    }
    let mut projections = Vec::new();
    let mut output = Vec::new();
    let mut seen = BTreeMap::new();
    let mut row_fields = BTreeSet::new();
    let mut aggregate = false;
    let mut non_grouped_calculation = false;
    for item in selected {
        let expression = &item["expression"];
        let compiled = compiler.expression(expression, 0, &mut BTreeSet::new())?;
        non_grouped_calculation |= !compiled.aggregate
            && !compiled.row_fields.is_empty()
            && text(expression, "kind")? != "field_ref";
        aggregate |= compiled.aggregate;
        row_fields.extend(compiled.row_fields);
        let alias = text(item, "alias")?;
        let base = if !alias.is_empty() {
            alias
        } else if text(expression, "kind")? == "field_ref" {
            text(expression, "name")?
        } else {
            return Err("unsupported");
        };
        let count = seen.entry(base.to_owned()).or_insert(0);
        let name = if *count == 0 {
            base.to_owned()
        } else {
            format!("{base}_{count}")
        };
        *count += 1;
        if output.contains(&name) {
            return Err("unsupported");
        }
        projections.push(format!("({}) AS {}", compiled.sql, identifier(&name)?));
        output.push(name);
    }
    if (aggregate || !groups.is_empty()) && !row_fields.is_subset(&group_names) {
        return Err("unsupported");
    }
    if (aggregate || !groups.is_empty()) && non_grouped_calculation {
        return Err("unsupported");
    }
    if !groups.is_empty() && !aggregate {
        return Err("unsupported");
    }
    let projection_params = std::mem::take(&mut compiler.params);
    let mut filters = Vec::new();
    for predicate in array(query, "filters", 256)? {
        filters.push(format!("({})", compiler.filter(predicate)?));
    }
    let mut order = Vec::new();
    for key in array(query, "sort_by", 256)? {
        let expression = &key["expression"];
        if !["field_ref", "measure_ref"].contains(&text(expression, "kind")?)
            || !array(expression, "children", 0)?.is_empty()
        {
            return Err("unsupported");
        }
        let entity = text(expression, "entity")?;
        if !entity.is_empty() && entity != compiler.dataset {
            return Err("unsupported");
        }
        let name = text(expression, "name")?;
        if text(expression, "kind")? == "measure_ref" && !metrics.contains_key(name) {
            return Err("unsupported");
        }
        let mut candidates = BTreeSet::new();
        for (index, item) in selected.iter().enumerate() {
            let projected = &item["expression"];
            if output[index] == name
                || (["field_ref", "measure_ref"].contains(&text(projected, "kind")?)
                    && text(projected, "name")? == name)
            {
                candidates.insert(index + 1);
            }
        }
        if candidates.len() != 1 {
            return Err("unsupported");
        }
        let position = candidates.first().ok_or("unsupported")?;
        order.push(match text(key, "direction")? {
            "asc" => format!("{position} ASC NULLS LAST"),
            "desc" => format!("{position} DESC NULLS FIRST"),
            _ => return Err("invalid"),
        });
    }
    if !groups.is_empty() {
        order.push("MIN(__snapshot_data.\"__snapshot_row\")".into());
    } else if !aggregate {
        order.push("__snapshot_data.\"__snapshot_row\"".into());
    }
    Ok(
        json!({"protocol": 1, "status": "ok", "projections": projections, "output_names": output,
        "group_sql": group_sql.join(", "), "aggregates": aggregate, "filter_sql": filters.join(" AND "),
        "projection_params": projection_params, "filter_params": compiler.params, "order_sql": order.join(", ")}),
    )
}

pub fn compile_bytes(input: &[u8]) -> Vec<u8> {
    let result = if input.len() > MAX_INPUT {
        Err("bounds")
    } else {
        match serde_json::from_slice::<Value>(input) {
            Ok(value) if value["protocol"].is_string() => return postgres::compile_bytes(input),
            Ok(value) => compile(&value),
            Err(_) => Err("invalid"),
        }
    };
    let response = match result {
        Ok(value) => value,
        Err(code) => json!({"protocol": 1, "status": code}),
    };
    let output = response.to_string().into_bytes();
    if output.len() > MAX_OUTPUT {
        b"{\"protocol\":1,\"status\":\"bounds\"}".to_vec()
    } else {
        output
    }
}
