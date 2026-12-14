use crate::dax::{self, Expr, ExprVal, MAX_FORMULA_BYTES, MAX_SCALAR_BYTES, normalize_int_str};
use crate::py::{Fail, Res, Tables, Work, dax_error, py_str, reject, strip, truthy, value_error};
use crate::request::{AstNode, Request};
use serde_json::{Map, Value, json};
use std::collections::{HashMap, HashSet};

fn data_type_of(value: Option<&Value>) -> &'static str {
    let Some(Value::String(token)) = value else {
        return "unknown";
    };
    match strip(token).to_ascii_lowercase().as_str() {
        "string" => "string",
        "integer" | "int64" | "int32" => "integer",
        "decimal" | "double" => "decimal",
        "boolean" => "boolean",
        "datetime" => "datetime",
        "date" => "date",
        "time" => "time",
        "binary" => "binary",
        "variant" => "variant",
        _ => "unknown",
    }
}

fn agg_map(token: &str) -> Option<&'static str> {
    match token {
        "sum" => Some("sum"),
        "average" | "avg" => Some("avg"),
        "min" => Some("min"),
        "max" => Some("max"),
        "count" => Some("count"),
        "distinctcount" => Some("count_distinct"),
        "countrows" => Some("count"),
        _ => None,
    }
}

fn normalize_cardinality(value: Option<&Value>, tables: &Tables) -> Res<Option<&'static str>> {
    match value {
        None => Ok(Some("many_to_one")),
        Some(Value::String(s)) => {
            if s.is_empty() {
                return Ok(Some("many_to_one"));
            }
            let norm = tables.lower(strip(s))?.replace('_', "");
            Ok(match norm.as_str() {
                "onetoone" => Some("one_to_one"),
                "onetomany" => Some("one_to_many"),
                "manytoone" => Some("many_to_one"),
                "manytomany" => Some("many_to_many"),
                _ => None,
            })
        }
        Some(_) => Ok(None),
    }
}

fn cross_filter(value: Option<&Value>, tables: &Tables) -> Res<&'static str> {
    let Some(Value::String(s)) = value else {
        return Ok("single");
    };
    let low = tables.lower(s)?;
    Ok(if low.contains("both") {
        "both"
    } else {
        "single"
    })
}

fn expression_text(node: &AstNode) -> String {
    let raw = match node.attrs.get("expression") {
        Some(Value::Null) | None => {
            if node.origin_tag == "calculated_column" && !node.raw_expression.is_null() {
                Some(&node.raw_expression)
            } else {
                None
            }
        }
        Some(other) => Some(other),
    };
    match raw {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(lines)) => {
            let mut joined = Vec::with_capacity(lines.len());
            for item in lines {
                let Some(line) = item.as_str() else {
                    return String::new();
                };
                joined.push(line);
            }
            joined.join("\n")
        }
        _ => String::new(),
    }
}

fn cmp_abs_digits(a: &str, b: &str) -> std::cmp::Ordering {
    a.len().cmp(&b.len()).then_with(|| a.cmp(b))
}

fn add_abs_digits(a: &str, b: &str) -> String {
    let ab = a.as_bytes();
    let bb = b.as_bytes();
    let mut i = ab.len();
    let mut j = bb.len();
    let mut carry = 0u8;
    let mut rev = Vec::with_capacity(ab.len().max(bb.len()) + 1);
    while i > 0 || j > 0 || carry > 0 {
        let da = if i > 0 {
            i -= 1;
            ab[i] - b'0'
        } else {
            0
        };
        let db = if j > 0 {
            j -= 1;
            bb[j] - b'0'
        } else {
            0
        };
        let sum = da + db + carry;
        rev.push(b'0' + (sum % 10));
        carry = sum / 10;
    }
    rev.reverse();
    String::from_utf8(rev).unwrap_or_else(|_| "0".to_owned())
}

fn sub_abs_digits(a: &str, b: &str) -> String {
    let ab = a.as_bytes();
    let bb = b.as_bytes();
    let mut i = ab.len();
    let mut j = bb.len();
    let mut borrow = 0i8;
    let mut rev = Vec::with_capacity(ab.len());
    while i > 0 {
        i -= 1;
        let da = (ab[i] - b'0') as i8 - borrow;
        let db = if j > 0 {
            j -= 1;
            (bb[j] - b'0') as i8
        } else {
            0
        };
        let mut diff = da - db;
        if diff < 0 {
            diff += 10;
            borrow = 1;
        } else {
            borrow = 0;
        }
        rev.push(b'0' + (diff as u8));
    }
    rev.reverse();
    let raw = String::from_utf8(rev).unwrap_or_else(|_| "0".to_owned());
    let trimmed = raw.trim_start_matches('0');
    if trimmed.is_empty() {
        "0".to_owned()
    } else {
        trimmed.to_owned()
    }
}

fn mul_abs_digits(a: &str, b: &str) -> String {
    if a == "0" || b == "0" {
        return "0".to_owned();
    }
    let ab = a.as_bytes();
    let bb = b.as_bytes();
    let mut acc = vec![0u32; ab.len() + bb.len()];
    for (i, &ca) in ab.iter().enumerate().rev() {
        let da = (ca - b'0') as u32;
        for (j, &cb) in bb.iter().enumerate().rev() {
            let db = (cb - b'0') as u32;
            let p = da * db + acc[i + j + 1];
            acc[i + j + 1] = p % 10;
            acc[i + j] += p / 10;
        }
    }
    let mut out = String::with_capacity(acc.len());
    for d in acc {
        if !(out.is_empty() && d == 0) {
            out.push((b'0' + d as u8) as char);
        }
    }
    if out.is_empty() { "0".to_owned() } else { out }
}

fn bigint_op(op: &str, left: &str, right: &str) -> Option<String> {
    let (lneg, ldigits) = if let Some(rest) = left.strip_prefix('-') {
        (true, rest)
    } else {
        (false, left)
    };
    let (rneg, rdigits) = if let Some(rest) = right.strip_prefix('-') {
        (true, rest)
    } else {
        (false, right)
    };
    let (neg, digits) = match op {
        "add" | "sub" => {
            let eff_rneg = if op == "sub" { !rneg } else { rneg };
            if lneg == eff_rneg {
                (lneg, add_abs_digits(ldigits, rdigits))
            } else {
                match cmp_abs_digits(ldigits, rdigits) {
                    std::cmp::Ordering::Equal => (false, "0".to_owned()),
                    std::cmp::Ordering::Greater => (lneg, sub_abs_digits(ldigits, rdigits)),
                    std::cmp::Ordering::Less => (eff_rneg, sub_abs_digits(rdigits, ldigits)),
                }
            }
        }
        "mul" => {
            let digits = mul_abs_digits(ldigits, rdigits);
            let neg = digits != "0" && (lneg ^ rneg);
            (neg, digits)
        }
        _ => return None,
    };
    let formatted = if neg && digits != "0" {
        format!("-{digits}")
    } else {
        digits
    };
    normalize_int_str(&formatted)
}

fn validate_folded_binary(op: &str, left: &ExprVal, right: &ExprVal) -> Res<()> {
    match (left, right, op) {
        (ExprVal::Str(a), ExprVal::Str(b), "concat") => {
            if a.len() + b.len() > MAX_SCALAR_BYTES {
                return Err(dax_error("calculated_column_semantics_unavailable"));
            }
            Ok(())
        }
        (ExprVal::Int(a), ExprVal::Int(b), "add" | "sub" | "mul") => {
            let Some(folded) = bigint_op(op, a, b) else {
                return Err(dax_error("calculated_column_semantics_unavailable"));
            };
            if folded.len() > 256 {
                return Err(dax_error("calculated_column_semantics_unavailable"));
            }
            Ok(())
        }
        (
            ExprVal::Int(_) | ExprVal::Float(_),
            ExprVal::Int(_) | ExprVal::Float(_),
            "add" | "sub" | "mul",
        ) => {
            let to_f64 = |val: &ExprVal| -> Option<f64> {
                match val {
                    ExprVal::Int(s) => s.parse::<f64>().ok().filter(|f| f.is_finite()),
                    ExprVal::Float(f) => Some(*f).filter(|v| v.is_finite()),
                    _ => None,
                }
            };
            let (Some(a), Some(b)) = (to_f64(left), to_f64(right)) else {
                return Err(dax_error("calculated_column_semantics_unavailable"));
            };
            let res = match op {
                "add" => a + b,
                "sub" => a - b,
                "mul" => a * b,
                _ => return Err(dax_error("calculated_column_semantics_unavailable")),
            };
            if !res.is_finite() {
                return Err(dax_error("calculated_column_semantics_unavailable"));
            }
            Ok(())
        }
        _ => Err(dax_error("calculated_column_semantics_unavailable")),
    }
}

fn bind_calculated_expression(
    expr: &Expr,
    entity: &str,
    fields: &HashMap<String, String>,
    tables: &Tables,
    work: &mut Work,
) -> Res<Expr> {
    enum Step<'a> {
        Enter(&'a Expr),
        Build(&'a Expr, usize),
    }

    let mut stack = vec![Step::Enter(expr)];
    let mut out: Vec<Expr> = Vec::new();

    while let Some(step) = stack.pop() {
        work.tick()?;
        match step {
            Step::Enter(node) => match node.kind.as_str() {
                "field_ref" => {
                    let cf = tables.casefold(&node.name)?;
                    let Some(resolved) = fields.get(&cf) else {
                        return Err(dax_error("calculated_column_reference_unavailable"));
                    };
                    if !node.entity.is_empty() && node.entity != entity {
                        return Err(dax_error("calculated_column_reference_unavailable"));
                    }
                    out.push(Expr {
                        kind: node.kind.clone(),
                        value: node.value.clone(),
                        data_type: node.data_type.clone(),
                        name: resolved.clone(),
                        entity: entity.to_owned(),
                        op: node.op.clone(),
                        distinct: node.distinct,
                        children: Vec::new(),
                    });
                }
                "literal" => out.push(node.clone()),
                _ => {
                    let count = node.children.len();
                    stack.push(Step::Build(node, count));
                    for child in node.children.iter().rev() {
                        stack.push(Step::Enter(child));
                    }
                }
            },
            Step::Build(node, count) => {
                let start = out.len().saturating_sub(count);
                let children = out.split_off(start);
                let mut cloned = node.clone();
                cloned.children = children;
                match node.kind.as_str() {
                    "conditional" => out.push(cloned),
                    "binary"
                        if node.op == "eq"
                            && cloned.children.len() == 2
                            && cloned.children[1].is_blank() =>
                    {
                        out.push(cloned)
                    }
                    "binary"
                        if matches!(node.op.as_str(), "add" | "sub" | "mul" | "concat")
                            && cloned.children.len() == 2
                            && cloned.children.iter().all(|c| c.kind == "literal") =>
                    {
                        validate_folded_binary(
                            &node.op,
                            &cloned.children[0].value,
                            &cloned.children[1].value,
                        )?;
                        out.push(cloned);
                    }
                    "unary"
                        if node.op == "neg"
                            && cloned.children.len() == 1
                            && cloned.children[0].kind == "literal"
                            && matches!(
                                cloned.children[0].value,
                                ExprVal::Int(_) | ExprVal::Float(_)
                            ) =>
                    {
                        out.push(cloned)
                    }
                    _ => return Err(dax_error("calculated_column_semantics_unavailable")),
                }
            }
        }
    }

    out.pop()
        .ok_or_else(|| dax_error("calculated_column_semantics_unavailable"))
}

fn calculated_expression_type(
    expr: &Expr,
    owner_field_types: &HashMap<&str, &'static str>,
) -> &'static str {
    enum Step<'a> {
        Enter(&'a Expr),
        Combine(&'a Expr, usize),
    }

    let mut stack = vec![Step::Enter(expr)];
    let mut results: Vec<&'static str> = Vec::new();

    while let Some(step) = stack.pop() {
        match step {
            Step::Enter(node) => match node.kind.as_str() {
                "literal" => {
                    let dt = match node.data_type.as_str() {
                        "string" => "string",
                        "integer" => "integer",
                        "decimal" => "decimal",
                        "boolean" => "boolean",
                        "datetime" => "datetime",
                        "date" => "date",
                        "time" => "time",
                        "binary" => "binary",
                        "variant" => "variant",
                        _ => "unknown",
                    };
                    results.push(dt);
                }
                "field_ref" => {
                    let dt = owner_field_types
                        .get(node.name.as_str())
                        .copied()
                        .unwrap_or("unknown");
                    results.push(dt);
                }
                "binary" if node.op == "eq" => results.push("boolean"),
                "binary" if node.op == "concat" => results.push("string"),
                _ => {
                    let count = node.children.len();
                    stack.push(Step::Combine(node, count));
                    for child in node.children.iter().rev() {
                        stack.push(Step::Enter(child));
                    }
                }
            },
            Step::Combine(node, count) => {
                let start = results.len().saturating_sub(count);
                let child_types = results.split_off(start);
                match node.kind.as_str() {
                    "conditional" => {
                        let picked = child_types
                            .iter()
                            .skip(1)
                            .copied()
                            .find(|&t| t != "unknown")
                            .unwrap_or("unknown");
                        results.push(picked);
                    }
                    "binary" => {
                        let res = if child_types.contains(&"decimal") {
                            "decimal"
                        } else {
                            "integer"
                        };
                        results.push(res);
                    }
                    _ => results.push(child_types.first().copied().unwrap_or("unknown")),
                }
            }
        }
    }

    results.pop().unwrap_or("unknown")
}

struct FieldOut {
    name: String,
    data_type: String,
    is_key: bool,
    hidden: bool,
    source_column: Value,
    expression: Option<Expr>,
}

struct MetricOut {
    name: String,
    expression: Expr,
    entity: String,
    data_type: String,
    format_string: Value,
    description: Value,
    hidden: bool,
}

struct EntityOut {
    name: String,
    fields: Vec<FieldOut>,
    grain_fields: Vec<String>,
    description: Value,
}

struct RelationshipOut {
    name: String,
    from_entity: String,
    from_fields: Vec<String>,
    to_entity: String,
    to_fields: Vec<String>,
    cardinality: &'static str,
    cross_filter: &'static str,
    active: bool,
    date_part: bool,
}

struct ParameterOut {
    name: String,
    data_type: String,
    is_set: bool,
    default_value: Value,
    allowed_values: Vec<Value>,
    description: String,
}

fn reject_calculated_cycles(fields: &[FieldOut], tables: &Tables, work: &mut Work) -> Res<()> {
    let mut calculated: HashMap<String, &Expr> = HashMap::new();
    for field in fields {
        if let Some(expr) = &field.expression {
            calculated.insert(tables.casefold(&field.name)?, expr);
        }
    }
    let mut dependents: HashMap<String, Vec<String>> =
        calculated.keys().map(|k| (k.clone(), Vec::new())).collect();
    let mut pending: HashMap<String, usize> = calculated.keys().map(|k| (k.clone(), 0)).collect();

    for (name, expression) in &calculated {
        work.tick()?;
        let mut nodes = vec![*expression];
        while let Some(node) = nodes.pop() {
            work.tick()?;
            let target = tables.casefold(&node.name)?;
            if node.kind == "field_ref" && calculated.contains_key(&target) {
                if let Some(count) = pending.get_mut(name) {
                    *count += 1;
                }
                if let Some(list) = dependents.get_mut(&target) {
                    list.push(name.clone());
                }
            }
            for child in &node.children {
                nodes.push(child);
            }
        }
    }

    let mut ready: Vec<String> = pending
        .iter()
        .filter_map(|(k, &v)| if v == 0 { Some(k.clone()) } else { None })
        .collect();
    let mut resolved = 0usize;
    while let Some(name) = ready.pop() {
        work.tick()?;
        resolved += 1;
        if let Some(deps) = dependents.get(&name) {
            for dep in deps {
                if let Some(count) = pending.get_mut(dep) {
                    *count -= 1;
                    if *count == 0 {
                        ready.push(dep.clone());
                    }
                }
            }
        }
    }
    if resolved != calculated.len() {
        return Err(dax_error("calculated_column_cycle"));
    }
    Ok(())
}

fn build_metric(
    node: &AstNode,
    expressions: &HashMap<usize, Option<Expr>>,
    node_idx: usize,
    notes: &mut Vec<String>,
    tables: &Tables,
) -> Res<MetricOut> {
    let raw = expression_text(node);
    let data_type = data_type_of(node.attrs.get("tmdl_data_type"));
    let fmt = node
        .attrs
        .get("format_string")
        .cloned()
        .unwrap_or_else(|| Value::String(String::new()));
    let description = node
        .attrs
        .get("description")
        .cloned()
        .unwrap_or_else(|| Value::String(String::new()));
    let expr = if raw.is_empty() {
        Expr::blank()
    } else if let Some(Some(lowered)) = expressions.get(&node_idx) {
        lowered.clone()
    } else {
        notes.push(format!(
            "measure {}: DAX not representable in neutral grammar; preserved as opaque DAX",
            tables.repr(&node.name)
        ));
        Expr {
            kind: "opaque".to_owned(),
            value: ExprVal::Str(raw),
            data_type: if data_type != "unknown" {
                data_type.to_owned()
            } else {
                "variant".to_owned()
            },
            name: "dax".to_owned(),
            entity: String::new(),
            op: String::new(),
            distinct: false,
            children: Vec::new(),
        }
    };
    Ok(MetricOut {
        name: node.name.clone(),
        expression: expr,
        entity: String::new(),
        data_type: if data_type != "unknown" {
            data_type.to_owned()
        } else {
            "decimal".to_owned()
        },
        format_string: fmt,
        description,
        hidden: node.attr_truthy("is_hidden"),
    })
}

fn check_unique<'a>(label: &str, names: impl Iterator<Item = &'a str>, tables: &Tables) -> Res<()> {
    let mut seen = HashSet::new();
    for name in names {
        if !seen.insert(name) {
            return Err(value_error(format!(
                "duplicate {label} name: {}",
                tables.repr(name)
            )));
        }
    }
    Ok(())
}

pub fn compile(req: &Request, work: &mut Work) -> Res<(Value, Vec<String>)> {
    let mut notes: Vec<String> = Vec::new();
    let mut entity_names: HashSet<String> = HashSet::new();
    let mut measure_names: HashMap<String, String> = HashMap::new();
    let mut measure_count = 0usize;

    for &idx in &req.walk_order {
        work.tick()?;
        let node = &req.nodes[idx];
        if node.kind == "datasource"
            && node.origin_tag == "table"
            && !node.attr_truthy("neutral_parameter_table")
        {
            entity_names.insert(node.name.clone());
        }
        if node.kind == "calculation"
            && node.origin_tag == "measure"
            && !node.attr_truthy("neutral_parameter_measure")
        {
            measure_count += 1;
            measure_names.insert(req.tables.casefold(&node.name)?, node.name.clone());
        }
    }
    if measure_names.len() != measure_count {
        return Err(dax_error("ambiguous_measure"));
    }

    let mut qualified_references: HashSet<(String, String)> = HashSet::new();
    let mut column_types: HashMap<(String, String), String> = HashMap::new();
    let mut snapshot_dates = HashSet::new();
    let mut calculated_names: HashSet<(String, String)> = HashSet::new();

    for &idx in &req.walk_order {
        work.tick()?;
        let node = &req.nodes[idx];
        if !entity_names.contains(&node.name) || node.origin_tag != "table" {
            continue;
        }
        for &child_idx in &node.children {
            let child = &req.nodes[child_idx];
            if child.origin_tag == "calculated_column" {
                let cf = (
                    req.tables.casefold(&node.name)?,
                    req.tables.casefold(&child.name)?,
                );
                if !calculated_names.insert(cf) {
                    return Err(dax_error("ambiguous_calculated_column"));
                }
            }
            if matches!(child.origin_tag.as_str(), "column" | "calculated_column") {
                if child.attr_truthy("snapshot_whole_days") {
                    snapshot_dates.insert((node.name.clone(), child.name.clone()));
                }
                column_types.insert(
                    (node.name.clone(), child.name.clone()),
                    data_type_of(child.attrs.get("tmdl_data_type")).to_owned(),
                );
            } else if child.origin_tag == "measure"
                && !child.attr_truthy("neutral_parameter_measure")
            {
            } else {
                continue;
            }
            let key = (
                req.tables.casefold(&node.name)?,
                req.tables.casefold(&child.name)?,
            );
            if !qualified_references.insert(key) {
                return Err(dax_error("ambiguous_reference"));
            }
        }
    }

    let mut expression_indices: Vec<usize> = Vec::new();
    let mut expressions: HashMap<usize, Option<Expr>> = HashMap::new();
    for &idx in &req.walk_order {
        work.tick()?;
        let node = &req.nodes[idx];
        if matches!(node.origin_tag.as_str(), "measure" | "calculated_column")
            && !node.attr_truthy("neutral_parameter_measure")
        {
            expression_indices.push(idx);
            let text = expression_text(node);
            let bounded =
                text.chars().count() <= MAX_FORMULA_BYTES && text.len() <= MAX_FORMULA_BYTES;
            let expr = if bounded {
                req.lowered.get(&idx).and_then(|e| e.as_ref()).cloned()
            } else {
                None
            };
            expressions.insert(idx, expr);
        }
    }

    let measure_indices: Vec<usize> = expression_indices
        .iter()
        .copied()
        .filter(|&idx| req.nodes[idx].origin_tag == "measure")
        .collect();
    let measure_pairs: Vec<(String, Option<&Expr>)> = measure_indices
        .iter()
        .map(|&idx| {
            (
                req.nodes[idx].name.clone(),
                expressions.get(&idx).and_then(|e| e.as_ref()),
            )
        })
        .collect();
    let expanded = dax::numeric_measure_costs(&measure_pairs, &column_types, work)?;
    for &idx in &measure_indices {
        if let Some(Some(expr)) = expressions.get(&idx) {
            let (_, uses_blank) = dax::classify_lowered(expr)?;
            if uses_blank
                && expanded
                    .get(&req.nodes[idx].name)
                    .and_then(|v| *v)
                    .is_none()
            {
                expressions.insert(idx, None);
            }
        } else if !snapshot_dates.is_empty() {
            let formula = expression_text(&req.nodes[idx]);
            if formula.len() <= MAX_FORMULA_BYTES {
                expressions.insert(idx, dax::average_elapsed_days(&formula, &snapshot_dates));
            }
        }
    }

    let mut entities: Vec<EntityOut> = Vec::new();
    let mut per_table_metrics: Vec<Vec<MetricOut>> = Vec::new();
    let mut table_metric_names: HashSet<String> = HashSet::new();

    for &idx in &req.walk_order {
        work.tick()?;
        let node = &req.nodes[idx];
        if node.kind != "datasource"
            || node.origin_tag != "table"
            || node.attr_truthy("neutral_parameter_table")
        {
            continue;
        }
        if node.name.is_empty() {
            return Err(value_error("Entity.name is required"));
        }
        let mut fields: Vec<FieldOut> = Vec::new();
        let mut key_fields: Vec<String> = Vec::new();
        let mut metrics: Vec<MetricOut> = Vec::new();
        let mut seen_cols: HashSet<String> = HashSet::new();
        let mut local_fields: HashMap<String, String> = HashMap::new();
        let mut owner_field_types: HashMap<&str, &'static str> = HashMap::new();

        for &child_idx in &node.children {
            let child = &req.nodes[child_idx];
            if matches!(child.origin_tag.as_str(), "column" | "calculated_column") {
                local_fields.insert(req.tables.casefold(&child.name)?, child.name.clone());
                owner_field_types
                    .entry(child.name.as_str())
                    .or_insert_with(|| data_type_of(child.attrs.get("tmdl_data_type")));
            }
        }

        for &child_idx in &node.children {
            work.tick()?;
            let child = &req.nodes[child_idx];
            if matches!(child.kind.as_str(), "field" | "calculation")
                && matches!(child.origin_tag.as_str(), "column" | "calculated_column")
            {
                if !seen_cols.insert(child.name.clone()) {
                    continue;
                }
                if child.name.is_empty() {
                    return Err(value_error("Field.name is required"));
                }
                let data_type = data_type_of(child.attrs.get("tmdl_data_type"));
                let mut expression: Option<Expr> = None;
                if child.origin_tag == "calculated_column" {
                    let attempt = (|| -> Res<Expr> {
                        let expr = expressions
                            .get(&child_idx)
                            .and_then(|e| e.as_ref())
                            .ok_or_else(|| dax_error("calculated_column_unrepresentable"))?;
                        let bound = bind_calculated_expression(
                            expr,
                            &node.name,
                            &local_fields,
                            &req.tables,
                            work,
                        )?;
                        let declared_token = match child.attrs.get("tmdl_data_type") {
                            Some(Value::String(s)) => req.tables.lower(strip(s))?,
                            None => String::new(),
                            Some(other) => req.tables.lower(strip(&py_str(other)?))?,
                        };
                        let result_type = calculated_expression_type(&bound, &owner_field_types);
                        if !bound.is_blank()
                            && (declared_token == "decimal"
                                || (!matches!(data_type, "unknown" | "variant")
                                    && result_type != data_type))
                        {
                            return Err(dax_error("calculated_column_type_conversion"));
                        }
                        Ok(bound)
                    })();
                    match attempt {
                        Ok(bound) => expression = Some(bound),
                        Err(
                            err @ Fail::Py {
                                class: "DaxEngineError",
                                ..
                            },
                        ) => {
                            let raw = expression_text(child);
                            if strip(&raw).is_empty() {
                                return Err(err);
                            }
                            notes.push(format!(
                                "calculated column {}.{}: DAX is preserved as opaque; dependent queries are unavailable",
                                node.name, child.name
                            ));
                            expression = Some(Expr {
                                kind: "opaque".to_owned(),
                                value: ExprVal::Str(raw),
                                data_type: if data_type != "unknown" {
                                    data_type.to_owned()
                                } else {
                                    "variant".to_owned()
                                },
                                name: "dax".to_owned(),
                                entity: String::new(),
                                op: String::new(),
                                distinct: false,
                                children: Vec::new(),
                            });
                        }
                        Err(other) => return Err(other),
                    }
                }
                let is_key = child.attr_truthy("is_key");
                let hidden = child.attr_truthy("is_hidden");
                let source_column = child
                    .attrs
                    .get("source_column")
                    .cloned()
                    .unwrap_or_else(|| Value::String(child.name.clone()));
                if is_key {
                    key_fields.push(child.name.clone());
                }
                let summarize_raw = match child.attrs.get("summarize_by") {
                    None => String::new(),
                    Some(v) => req.tables.lower(&py_str(v)?)?,
                };
                if !matches!(summarize_raw.as_str(), "" | "none" | "donotsummarize")
                    && let Some(aggregation) = agg_map(&summarize_raw)
                    && !measure_names.contains_key(&req.tables.casefold(&child.name)?)
                {
                    let metric_expr = Expr {
                        kind: "agg".to_owned(),
                        value: ExprVal::Null,
                        data_type: "unknown".to_owned(),
                        name: aggregation.to_owned(),
                        entity: String::new(),
                        op: String::new(),
                        distinct: false,
                        children: vec![Expr {
                            kind: "field_ref".to_owned(),
                            value: ExprVal::Null,
                            data_type: "unknown".to_owned(),
                            name: child.name.clone(),
                            entity: node.name.clone(),
                            op: String::new(),
                            distinct: false,
                            children: Vec::new(),
                        }],
                    };
                    metrics.push(MetricOut {
                        name: child.name.clone(),
                        expression: metric_expr,
                        entity: node.name.clone(),
                        data_type: data_type.to_owned(),
                        format_string: Value::String(String::new()),
                        description: Value::String(String::new()),
                        hidden: false,
                    });
                }
                fields.push(FieldOut {
                    name: child.name.clone(),
                    data_type: data_type.to_owned(),
                    is_key,
                    hidden,
                    source_column,
                    expression,
                });
            } else if child.kind == "calculation" && child.origin_tag == "measure" {
                if child.attr_truthy("neutral_parameter_measure") {
                    continue;
                }
                if child.name.is_empty() {
                    return Err(value_error("Metric.name is required"));
                }
                let mut metric =
                    build_metric(child, &expressions, child_idx, &mut notes, &req.tables)?;
                metric.entity.clone_from(&node.name);
                metrics.push(metric);
            }
        }
        reject_calculated_cycles(&fields, &req.tables, work)?;
        for metric in &metrics {
            table_metric_names.insert(metric.name.clone());
        }
        let description = node
            .attrs
            .get("description")
            .cloned()
            .unwrap_or_else(|| Value::String(String::new()));
        entities.push(EntityOut {
            name: node.name.clone(),
            fields,
            grain_fields: key_fields,
            description,
        });
        per_table_metrics.push(metrics);
    }

    let mut known_types: HashMap<(String, String), String> = HashMap::new();
    for entity in &entities {
        for field in &entity.fields {
            if !matches!(field.data_type.as_str(), "unknown" | "variant") {
                known_types.insert(
                    (entity.name.clone(), field.name.clone()),
                    field.data_type.clone(),
                );
            }
        }
    }
    let mut table_nodes: HashMap<&str, usize> = HashMap::new();
    for &idx in &req.walk_order {
        let node = &req.nodes[idx];
        if node.kind == "datasource" && node.origin_tag == "table" {
            table_nodes.insert(node.name.as_str(), idx);
        }
    }
    let max_passes = entities.len().max(1);
    for _ in 0..max_passes {
        work.tick()?;
        let mut changed = false;
        for entity in &mut entities {
            let mut partition_expression = String::new();
            if let Some(&t_idx) = table_nodes.get(entity.name.as_str()) {
                for &c_idx in &req.nodes[t_idx].children {
                    let child = &req.nodes[c_idx];
                    if child.origin_tag == "partition" {
                        let sk = match child.attrs.get("source_kind") {
                            None => String::new(),
                            Some(v) => req.tables.casefold(&py_str(v)?)?,
                        };
                        if sk == "calculated" {
                            let se = match child.attrs.get("source_expression") {
                                None | Some(Value::Null) => String::new(),
                                Some(v) => py_str(v)?,
                            };
                            if !se.is_empty() {
                                partition_expression = se;
                                break;
                            }
                        }
                    }
                }
            }
            let (aliases, table_source) = dax::calculated_table_aliases(&partition_expression);
            for field in &mut entity.fields {
                if !matches!(field.data_type.as_str(), "unknown" | "variant") {
                    continue;
                }
                let mut inferred: Option<String> = None;
                let mut provenance = String::new();
                if let Value::String(sc) = &field.source_column
                    && let Some((tbl, col)) = dax::column_reference(sc)
                {
                    inferred = dax::lookup_field_type(&known_types, &tbl, &col, &req.tables)?;
                    provenance = format!("sourceColumn {}", req.tables.repr(sc));
                }
                if inferred.is_none()
                    && let Some(alias_expr) = aliases.get(&field.name)
                {
                    inferred = dax::infer_dax_value_type(
                        alias_expr,
                        &known_types,
                        &table_source,
                        &req.tables,
                    )?;
                    provenance = format!("calculated-table alias {}", req.tables.repr(alias_expr));
                }
                let Some(dt) = inferred else {
                    continue;
                };
                field.data_type = dt.clone();
                known_types.insert((entity.name.clone(), field.name.clone()), dt.clone());
                notes.push(format!(
                    "calculated table {} field {}: inferred {} from {}",
                    req.tables.repr(&entity.name),
                    req.tables.repr(&field.name),
                    dt,
                    provenance
                ));
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }

    let mut standalone_metrics: Vec<MetricOut> = Vec::new();
    for &idx in &req.walk_order {
        work.tick()?;
        let node = &req.nodes[idx];
        if node.kind == "calculation"
            && node.origin_tag == "measure"
            && !node.attr_truthy("neutral_parameter_measure")
            && !table_metric_names.contains(&node.name)
        {
            if node.name.is_empty() {
                return Err(value_error("Metric.name is required"));
            }
            standalone_metrics.push(build_metric(
                node,
                &expressions,
                idx,
                &mut notes,
                &req.tables,
            )?);
        }
    }

    let mut metrics: Vec<MetricOut> = Vec::new();
    let mut seen_metrics: HashSet<String> = HashSet::new();
    for list in per_table_metrics {
        for m in list {
            if seen_metrics.insert(m.name.clone()) {
                metrics.push(m);
            }
        }
    }
    for m in standalone_metrics {
        if seen_metrics.insert(m.name.clone()) {
            metrics.push(m);
        }
    }

    let mut relationships: Vec<RelationshipOut> = Vec::new();
    for &idx in &req.walk_order {
        work.tick()?;
        let node = &req.nodes[idx];
        if node.kind != "relationship" || node.origin_tag != "relationship" {
            continue;
        }
        let from_table = node.attr_str_or("from_table", "").unwrap_or("");
        let to_table = node.attr_str_or("to_table", "").unwrap_or("");
        let from_cols: Vec<String> = match node.attrs.get("from_columns") {
            None => Vec::new(),
            Some(Value::String(s)) => vec![s.clone()],
            Some(Value::Array(items)) => items.iter().map(py_str).collect::<Res<Vec<String>>>()?,
            Some(_) => return reject("unsupported_relationship_columns"),
        };
        let to_cols: Vec<String> = match node.attrs.get("to_columns") {
            None => Vec::new(),
            Some(Value::String(s)) => vec![s.clone()],
            Some(Value::Array(items)) => items.iter().map(py_str).collect::<Res<Vec<String>>>()?,
            Some(_) => return reject("unsupported_relationship_columns"),
        };
        let date_part = match node.attrs.get("join_key_mode") {
            None => false,
            Some(Value::String(mode)) if mode == "exact" => false,
            Some(Value::String(mode)) if mode == "date_part" => true,
            Some(_) => {
                return Err(value_error(format!(
                    "relationship {}: unsupported join_key_mode",
                    req.tables.repr(&node.name)
                )));
            }
        };
        if from_table.is_empty()
            || to_table.is_empty()
            || from_cols.is_empty()
            || to_cols.is_empty()
            || !entity_names.contains(from_table)
            || !entity_names.contains(to_table)
        {
            if date_part {
                return Err(value_error(format!(
                    "relationship {}: date_part endpoints are unresolved",
                    req.tables.repr(&node.name)
                )));
            }
            notes.push(format!(
                "relationship {}: endpoints not in known entities, skipped",
                req.tables.repr(&node.name)
            ));
            continue;
        }
        let Some(cardinality) = normalize_cardinality(node.attrs.get("cardinality"), &req.tables)?
        else {
            if date_part {
                return Err(value_error(format!(
                    "relationship {}: date_part cardinality unsupported",
                    req.tables.repr(&node.name)
                )));
            }
            notes.push(format!(
                "relationship {}: unsupported cardinality, skipped",
                req.tables.repr(&node.name)
            ));
            continue;
        };
        if node.name.is_empty() {
            return Err(value_error("Relationship.name is required"));
        }
        if from_cols.len() != to_cols.len() {
            return Err(value_error(format!(
                "relationship {}: from_fields/to_fields length mismatch",
                req.tables.repr(&node.name)
            )));
        }
        let cross_filter_dir = cross_filter(node.attrs.get("cross_filter"), &req.tables)?;
        let active = node.attrs.get("is_active").is_none_or(truthy);
        if date_part && from_cols.len() != 1 {
            return Err(value_error(format!(
                "relationship {}: date_part requires a single key pair",
                req.tables.repr(&node.name)
            )));
        }
        relationships.push(RelationshipOut {
            name: node.name.clone(),
            from_entity: from_table.to_owned(),
            from_fields: from_cols,
            to_entity: to_table.to_owned(),
            to_fields: to_cols,
            cardinality,
            cross_filter: cross_filter_dir,
            active,
            date_part,
        });
    }

    let mut parameters: Vec<ParameterOut> = Vec::new();
    for &idx in &req.walk_order {
        work.tick()?;
        let node = &req.nodes[idx];
        if node.kind != "parameter" {
            continue;
        }
        let kind_token = match node.attrs.get("kind") {
            None => String::new(),
            Some(v) => req.tables.lower(&py_str(v)?)?,
        };
        if !kind_token.is_empty() && kind_token != "parameter" {
            notes.push(format!(
                "expression {}: kind={} not a parameter; skipped",
                req.tables.repr(&node.name),
                req.tables.repr(&kind_token)
            ));
            continue;
        }
        if node.name.is_empty() {
            return Err(value_error("Parameter.name is required"));
        }
        if node.origin_tag == "neutral_parameter" {
            let dt_str = match node.attrs.get("data_type") {
                None => String::new(),
                Some(v) => py_str(v)?,
            };
            let data_type = data_type_of(Some(&Value::String(dt_str)));
            let is_set = node.attr_truthy("is_set");
            let default_value = node
                .attrs
                .get("default_value")
                .cloned()
                .unwrap_or(Value::Null);
            let py_type = |v: &Value| match v {
                Value::Null => "NoneType",
                Value::Bool(_) => "bool",
                Value::Number(n) => {
                    if n.as_i64().is_some() || n.as_u64().is_some() {
                        "int"
                    } else {
                        "float"
                    }
                }
                Value::String(_) => "str",
                Value::Array(_) => "list",
                Value::Object(_) => "dict",
            };
            if is_set {
                if !default_value.is_null() {
                    let Some(items) = default_value.as_array() else {
                        return Err(value_error(format!(
                            "set Parameter.default_value must be a tuple of scalars or None, got {}",
                            py_type(&default_value)
                        )));
                    };
                    for item in items {
                        if !item.is_null()
                            && !item.is_boolean()
                            && !item.is_number()
                            && !item.is_string()
                        {
                            return Err(value_error(format!(
                                "set Parameter.default_value items must be scalars (bool, int, float, str), got {}",
                                py_type(item)
                            )));
                        }
                    }
                }
            } else if default_value.is_array() {
                return Err(value_error(
                    "ordinary Parameter.default_value must be a scalar or None, not a sequence; set parameters must declare is_set=True",
                ));
            } else if !default_value.is_null()
                && !default_value.is_boolean()
                && !default_value.is_number()
                && !default_value.is_string()
            {
                return Err(value_error(format!(
                    "Parameter.default_value must be a scalar (bool, int, float, str) or None, got {}",
                    py_type(&default_value)
                )));
            }
            let allowed_values = match node.attrs.get("allowed_values") {
                None => Vec::new(),
                Some(Value::Array(items)) => {
                    for item in items {
                        if !item.is_null()
                            && !item.is_boolean()
                            && !item.is_number()
                            && !item.is_string()
                        {
                            return Err(value_error(format!(
                                "Parameter.allowed_values must contain scalars (bool, int, float, str), got {}",
                                py_type(item)
                            )));
                        }
                    }
                    items.clone()
                }
                Some(_) => return reject("unsupported_parameter_allowed_values"),
            };
            let description = match node.attrs.get("description") {
                None => String::new(),
                Some(v) => py_str(v)?,
            };
            parameters.push(ParameterOut {
                name: node.name.clone(),
                data_type: data_type.to_owned(),
                is_set,
                default_value,
                allowed_values,
                description,
            });
        } else {
            let raw = node
                .attrs
                .get("expression")
                .cloned()
                .unwrap_or_else(|| Value::String(String::new()));
            let description = if truthy(&raw) {
                format!("[raw expression] {}", py_str(&raw)?)
            } else {
                String::new()
            };
            parameters.push(ParameterOut {
                name: node.name.clone(),
                data_type: "unknown".to_owned(),
                is_set: false,
                default_value: Value::Null,
                allowed_values: Vec::new(),
                description,
            });
        }
    }

    check_unique(
        "entity",
        entities.iter().map(|e| e.name.as_str()),
        &req.tables,
    )?;
    check_unique(
        "metric",
        metrics.iter().map(|m| m.name.as_str()),
        &req.tables,
    )?;
    check_unique(
        "parameter",
        parameters.iter().map(|p| p.name.as_str()),
        &req.tables,
    )?;
    check_unique(
        "relationship",
        relationships.iter().map(|r| r.name.as_str()),
        &req.tables,
    )?;

    let model_name = if req.root_name.is_empty() {
        "powerbi_model"
    } else {
        req.root_name.as_str()
    };
    let description = if notes.is_empty() {
        "Compiled from Power BI Source AST (best-effort).".to_owned()
    } else {
        format!(
            "Compiled from Power BI Source AST (best-effort). Approximations:\n - {}",
            notes.join("\n - ")
        )
    };

    let mut entities_json = Vec::with_capacity(entities.len());
    for entity in entities {
        let mut fields_json = Vec::with_capacity(entity.fields.len());
        for field in entity.fields {
            let expr_val = match field.expression {
                None => Value::Null,
                Some(e) => dax::expr_to_json(&e)?,
            };
            let mut fmap = Map::new();
            fmap.insert("name".to_owned(), Value::String(field.name));
            fmap.insert("data_type".to_owned(), Value::String(field.data_type));
            fmap.insert("is_key".to_owned(), Value::Bool(field.is_key));
            fmap.insert("nullable".to_owned(), Value::Bool(true));
            fmap.insert("hidden".to_owned(), Value::Bool(field.hidden));
            fmap.insert("description".to_owned(), Value::String(String::new()));
            fmap.insert("source_column".to_owned(), field.source_column);
            fmap.insert("expression".to_owned(), expr_val);
            fields_json.push(Value::Object(fmap));
        }
        let grain_val = if entity.grain_fields.is_empty() {
            Value::Null
        } else {
            json!({
                "fields": entity.grain_fields,
                "description": ""
            })
        };
        let mut emap = Map::new();
        emap.insert("name".to_owned(), Value::String(entity.name));
        emap.insert("fields".to_owned(), Value::Array(fields_json));
        emap.insert("grain".to_owned(), grain_val);
        emap.insert("description".to_owned(), entity.description);
        emap.insert("hidden".to_owned(), Value::Bool(false));
        entities_json.push(Value::Object(emap));
    }

    let mut relationships_json = Vec::with_capacity(relationships.len());
    for rel in relationships {
        let mut rel_json = json!({
            "name": rel.name,
            "from_entity": rel.from_entity,
            "from_fields": rel.from_fields,
            "to_entity": rel.to_entity,
            "to_fields": rel.to_fields,
            "cardinality": rel.cardinality,
            "cross_filter": rel.cross_filter,
            "active": rel.active,
            "description": ""
        });
        if rel.date_part {
            rel_json["join_key_mode"] = json!("date_part");
        }
        relationships_json.push(rel_json);
    }

    let mut metrics_json = Vec::with_capacity(metrics.len());
    for metric in metrics {
        let mut mmap = Map::new();
        mmap.insert("name".to_owned(), Value::String(metric.name));
        mmap.insert(
            "expression".to_owned(),
            dax::expr_to_json(&metric.expression)?,
        );
        mmap.insert("entity".to_owned(), Value::String(metric.entity));
        mmap.insert("data_type".to_owned(), Value::String(metric.data_type));
        mmap.insert("format_string".to_owned(), metric.format_string);
        mmap.insert("description".to_owned(), metric.description);
        mmap.insert("hidden".to_owned(), Value::Bool(metric.hidden));
        metrics_json.push(Value::Object(mmap));
    }

    let mut params_json = Vec::with_capacity(parameters.len());
    for p in parameters {
        params_json.push(json!({
            "name": p.name,
            "data_type": p.data_type,
            "is_set": p.is_set,
            "default_value": p.default_value,
            "allowed_values": p.allowed_values,
            "expression": Value::Null,
            "description": p.description
        }));
    }

    let mut model = Map::new();
    model.insert(
        "schema_version".to_owned(),
        Value::String(req.model_schema_version.clone()),
    );
    model.insert("name".to_owned(), Value::String(model_name.to_owned()));
    model.insert("entities".to_owned(), Value::Array(entities_json));
    model.insert("relationships".to_owned(), Value::Array(relationships_json));
    model.insert("metrics".to_owned(), Value::Array(metrics_json));
    model.insert("parameters".to_owned(), Value::Array(params_json));
    model.insert("filters".to_owned(), Value::Array(Vec::new()));
    model.insert("rls_intents".to_owned(), Value::Array(Vec::new()));
    model.insert("description".to_owned(), Value::String(description));

    Ok((Value::Object(model), notes))
}
