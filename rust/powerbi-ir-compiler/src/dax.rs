use crate::py::{Fail, Res, Tables, Work, dax_error, is_py_space, reject, strip};
use serde_json::{Map, Number, Value};
use std::collections::{HashMap, HashSet};

pub const MAX_FORMULA_BYTES: usize = 16384;
pub const MAX_SCALAR_BYTES: usize = 4096;
pub const MAX_TREE_DEPTH: usize = 64;
pub const MAX_VISITS: usize = 8192;
pub const MAX_MODEL_VISITS: usize = 65536;
const WHOLE_MIN: i128 = -(1_i128 << 63) + 1;
const WHOLE_MAX: i128 = (1_i128 << 63) - 2;
const EXACT_DOUBLE_INTEGER: i128 = 1_i128 << 53;

#[derive(Clone, Debug)]
pub enum ExprVal {
    Null,
    Bool(bool),
    Int(String),
    Float(f64),
    Str(String),
}

impl PartialEq for ExprVal {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (ExprVal::Null, ExprVal::Null) => true,
            (ExprVal::Bool(a), ExprVal::Bool(b)) => a == b,
            (ExprVal::Int(a), ExprVal::Int(b)) => a == b,
            (ExprVal::Float(a), ExprVal::Float(b)) => a.to_bits() == b.to_bits(),
            (ExprVal::Str(a), ExprVal::Str(b)) => a == b,
            _ => false,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Expr {
    pub kind: String,
    pub value: ExprVal,
    pub data_type: String,
    pub name: String,
    pub entity: String,
    pub op: String,
    pub distinct: bool,
    pub children: Vec<Expr>,
}

impl Expr {
    pub fn blank() -> Self {
        Self {
            kind: "literal".to_owned(),
            value: ExprVal::Null,
            data_type: "unknown".to_owned(),
            name: String::new(),
            entity: String::new(),
            op: String::new(),
            distinct: false,
            children: Vec::new(),
        }
    }

    pub fn is_blank(&self) -> bool {
        self.kind == "literal" && matches!(self.value, ExprVal::Null) && self.data_type == "unknown"
    }

    pub fn is_zero(&self) -> bool {
        self.kind == "literal"
            && matches!(&self.value, ExprVal::Int(s) if s == "0")
            && self.data_type == "integer"
    }
}

fn normalize_int_str(raw: &str) -> Option<String> {
    let bytes = raw.as_bytes();
    if bytes.is_empty() {
        return None;
    }
    let (neg, digits) = if bytes[0] == b'-' {
        (true, &raw[1..])
    } else if bytes[0] == b'+' {
        (false, &raw[1..])
    } else {
        (false, raw)
    };
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let trimmed = digits.trim_start_matches('0');
    if trimmed.is_empty() {
        Some("0".to_owned())
    } else if neg {
        Some(format!("-{trimmed}"))
    } else {
        Some(trimmed.to_owned())
    }
}

pub fn json_to_expr(root: &Value, work: &mut Work) -> Res<Expr> {
    enum Step<'a> {
        Enter(&'a Value, usize),
        Build {
            kind: String,
            value: ExprVal,
            data_type: String,
            name: String,
            entity: String,
            op: String,
            distinct: bool,
            count: usize,
        },
    }

    let mut stack = vec![Step::Enter(root, 1)];
    let mut out: Vec<Expr> = Vec::new();
    let mut visits = 0usize;

    while let Some(step) = stack.pop() {
        work.tick()?;
        match step {
            Step::Enter(val, depth) => {
                visits += 1;
                if depth > MAX_TREE_DEPTH || visits > MAX_VISITS {
                    return reject("expression_limit");
                }
                let Value::Object(map) = val else {
                    return reject("invalid_lowered_expression");
                };
                if map.len() != 8 {
                    return reject("invalid_lowered_expression");
                }
                let kind = map
                    .get("kind")
                    .and_then(Value::as_str)
                    .ok_or(Fail::Reject("invalid_lowered_expression"))?
                    .to_owned();
                let data_type = map
                    .get("data_type")
                    .and_then(Value::as_str)
                    .ok_or(Fail::Reject("invalid_lowered_expression"))?
                    .to_owned();
                let name = map
                    .get("name")
                    .and_then(Value::as_str)
                    .ok_or(Fail::Reject("invalid_lowered_expression"))?
                    .to_owned();
                let entity = map
                    .get("entity")
                    .and_then(Value::as_str)
                    .ok_or(Fail::Reject("invalid_lowered_expression"))?
                    .to_owned();
                let op = map
                    .get("op")
                    .and_then(Value::as_str)
                    .ok_or(Fail::Reject("invalid_lowered_expression"))?
                    .to_owned();
                let distinct = map
                    .get("distinct")
                    .and_then(Value::as_bool)
                    .ok_or(Fail::Reject("invalid_lowered_expression"))?;
                let raw_value = map
                    .get("value")
                    .ok_or(Fail::Reject("invalid_lowered_expression"))?;
                let value = match raw_value {
                    Value::Null => ExprVal::Null,
                    Value::Bool(b) => ExprVal::Bool(*b),
                    Value::String(s) => ExprVal::Str(s.clone()),
                    Value::Number(n) => {
                        let s = n.to_string();
                        if s.contains('.') || s.contains('e') || s.contains('E') {
                            let f = s
                                .parse::<f64>()
                                .map_err(|_| Fail::Reject("invalid_lowered_expression"))?;
                            if !f.is_finite() {
                                return reject("invalid_lowered_expression");
                            }
                            ExprVal::Float(f)
                        } else {
                            let norm = normalize_int_str(&s)
                                .ok_or(Fail::Reject("invalid_lowered_expression"))?;
                            ExprVal::Int(norm)
                        }
                    }
                    _ => return reject("invalid_lowered_expression"),
                };
                let children = map
                    .get("children")
                    .and_then(Value::as_array)
                    .ok_or(Fail::Reject("invalid_lowered_expression"))?;
                let count = children.len();
                stack.push(Step::Build {
                    kind,
                    value,
                    data_type,
                    name,
                    entity,
                    op,
                    distinct,
                    count,
                });
                for child in children.iter().rev() {
                    stack.push(Step::Enter(child, depth + 1));
                }
            }
            Step::Build {
                kind,
                value,
                data_type,
                name,
                entity,
                op,
                distinct,
                count,
            } => {
                let start = out.len().saturating_sub(count);
                let children = out.split_off(start);
                out.push(Expr {
                    kind,
                    value,
                    data_type,
                    name,
                    entity,
                    op,
                    distinct,
                    children,
                });
            }
        }
    }
    out.pop().ok_or(Fail::Reject("invalid_lowered_expression"))
}

pub fn expr_to_json(root: &Expr) -> Res<Value> {
    enum Step<'a> {
        Enter(&'a Expr),
        Build {
            kind: &'a str,
            value: &'a ExprVal,
            data_type: &'a str,
            name: &'a str,
            entity: &'a str,
            op: &'a str,
            distinct: bool,
            count: usize,
        },
    }

    let mut stack = vec![Step::Enter(root)];
    let mut out: Vec<Value> = Vec::new();

    while let Some(step) = stack.pop() {
        match step {
            Step::Enter(node) => {
                let count = node.children.len();
                stack.push(Step::Build {
                    kind: &node.kind,
                    value: &node.value,
                    data_type: &node.data_type,
                    name: &node.name,
                    entity: &node.entity,
                    op: &node.op,
                    distinct: node.distinct,
                    count,
                });
                for child in node.children.iter().rev() {
                    stack.push(Step::Enter(child));
                }
            }
            Step::Build {
                kind,
                value,
                data_type,
                name,
                entity,
                op,
                distinct,
                count,
            } => {
                let start = out.len().saturating_sub(count);
                let children = out.split_off(start);
                let val_json = match value {
                    ExprVal::Null => Value::Null,
                    ExprVal::Bool(b) => Value::Bool(*b),
                    ExprVal::Int(s) => Value::Number(
                        serde_json::from_str::<Number>(s)
                            .map_err(|_| Fail::Reject("invalid_int_serialization"))?,
                    ),
                    ExprVal::Float(f) => {
                        Value::Number(Number::from_f64(*f).ok_or(Fail::Reject("nonfinite_float"))?)
                    }
                    ExprVal::Str(s) => Value::String(s.clone()),
                };
                let mut map = Map::new();
                map.insert("kind".to_owned(), Value::String(kind.to_owned()));
                map.insert("value".to_owned(), val_json);
                map.insert("data_type".to_owned(), Value::String(data_type.to_owned()));
                map.insert("name".to_owned(), Value::String(name.to_owned()));
                map.insert("entity".to_owned(), Value::String(entity.to_owned()));
                map.insert("op".to_owned(), Value::String(op.to_owned()));
                map.insert("distinct".to_owned(), Value::Bool(distinct));
                map.insert("children".to_owned(), Value::Array(children));
                out.push(Value::Object(map));
            }
        }
    }
    out.pop().ok_or(Fail::Reject("invalid_expr_serialization"))
}

pub fn validate_expression(expr: &Expr) -> Res<usize> {
    let mut visits = 0usize;
    let mut pending = vec![(expr, 1usize)];
    while let Some((node, depth)) = pending.pop() {
        visits += 1;
        if depth > MAX_TREE_DEPTH || visits > MAX_VISITS {
            return Err(dax_error("expression_limit"));
        }
        for s in [&node.name, &node.entity, &node.kind, &node.op] {
            if s.len() > MAX_SCALAR_BYTES {
                return Err(dax_error("scalar_limit"));
            }
        }
        match &node.value {
            ExprVal::Str(s) if s.len() > MAX_SCALAR_BYTES => {
                return Err(dax_error("scalar_limit"));
            }
            ExprVal::Float(f) if !f.is_finite() => {
                return Err(dax_error("scalar_limit"));
            }
            ExprVal::Int(s) if s.len() > 256 => {
                return Err(dax_error("scalar_limit"));
            }
            _ => {}
        }
        for child in &node.children {
            pending.push((child, depth + 1));
        }
    }
    Ok(visits)
}

fn blank_tested(node: &Expr) -> Option<&Expr> {
    if node.kind == "binary"
        && node.op == "eq"
        && node.children.len() == 2
        && node.children[1].is_blank()
    {
        Some(&node.children[0])
    } else {
        None
    }
}

fn count_indicator(node: &Expr) -> bool {
    let [condition, missing, present] = node.children.as_slice() else {
        return false;
    };
    let text = condition.kind == "binary" && condition.op == "or";
    let test = if text {
        let [null, empty] = condition.children.as_slice() else {
            return false;
        };
        let [field, literal] = empty.children.as_slice() else {
            return false;
        };
        if empty.kind != "binary"
            || empty.op != "eq"
            || literal.kind != "literal"
            || !matches!(&literal.value, ExprVal::Str(s) if s.is_empty())
            || blank_tested(null) != Some(field)
        {
            return false;
        }
        null
    } else {
        condition
    };
    let one = |v: &Expr| {
        v.kind == "literal"
            && v.data_type == "integer"
            && matches!(&v.value, ExprVal::Int(s) if s == "1")
    };
    blank_tested(test).is_some_and(|field| field.kind == "field_ref")
        && ((one(missing) && present.is_blank()) || (!text && missing.is_blank() && one(present)))
}

fn zero_filled(node: &Expr, operand: &Expr) -> bool {
    node.kind == "conditional"
        && node.children.len() == 3
        && blank_tested(&node.children[0]).is_some_and(|t| t == operand)
        && node.children[1].is_zero()
        && node.children[2] == *operand
}

fn blank_guarded(node: &Expr, op: &str, operand: &Expr, zero_left: bool) -> bool {
    if node.kind != "conditional" || node.children.len() != 3 || !node.children[1].is_blank() {
        return false;
    }
    let computed = &node.children[2];
    let Some(tested) = blank_tested(&node.children[0]) else {
        return false;
    };
    if tested != operand
        || computed.kind != "binary"
        || computed.op != op
        || computed.children.len() != 2
    {
        return false;
    }
    let zero_idx = if zero_left { 0 } else { 1 };
    let op_idx = if zero_left { 1 } else { 0 };
    computed.children[zero_idx].is_zero() && computed.children[op_idx] == *operand
}

#[derive(Clone)]
enum SortVal {
    None,
    Bool(()),
    Str(String),
    Int(i128),
    Float(f64),
    DataType(Option<String>),
}

#[derive(Clone)]
struct SortResult {
    sort: &'static str,
    val: SortVal,
}

fn check_number(val: &ExprVal) -> Res<SortVal> {
    match val {
        ExprVal::Int(s) => {
            let n = s
                .parse::<i128>()
                .map_err(|_| dax_error("unsupported_semantics"))?;
            if !(WHOLE_MIN..=WHOLE_MAX).contains(&n) {
                return Err(dax_error("unsupported_semantics"));
            }
            Ok(SortVal::Int(n))
        }
        ExprVal::Float(f) => {
            if !f.is_finite() {
                return Err(dax_error("unsupported_semantics"));
            }
            Ok(SortVal::Float(*f))
        }
        _ => Err(dax_error("unsupported_semantics")),
    }
}

fn fold_sort(op: &str, left: &SortVal, right: &SortVal) -> Res<SortVal> {
    match (left, right) {
        (SortVal::Int(a), SortVal::Int(b)) => match op {
            "add" => {
                let res = a
                    .checked_add(*b)
                    .ok_or_else(|| dax_error("unsupported_semantics"))?;
                if !(WHOLE_MIN..=WHOLE_MAX).contains(&res) {
                    return Err(dax_error("unsupported_semantics"));
                }
                Ok(SortVal::Int(res))
            }
            "sub" => {
                let res = a
                    .checked_sub(*b)
                    .ok_or_else(|| dax_error("unsupported_semantics"))?;
                if !(WHOLE_MIN..=WHOLE_MAX).contains(&res) {
                    return Err(dax_error("unsupported_semantics"));
                }
                Ok(SortVal::Int(res))
            }
            "mul" => {
                let res = a
                    .checked_mul(*b)
                    .ok_or_else(|| dax_error("unsupported_semantics"))?;
                if !(WHOLE_MIN..=WHOLE_MAX).contains(&res) {
                    return Err(dax_error("unsupported_semantics"));
                }
                Ok(SortVal::Int(res))
            }
            "div" => {
                if *b == 0 || a.unsigned_abs().max(b.unsigned_abs()) > EXACT_DOUBLE_INTEGER as u128
                {
                    return Err(dax_error("unsupported_semantics"));
                }
                let res = (*a as f64) / (*b as f64);
                if !res.is_finite() {
                    return Err(dax_error("unsupported_semantics"));
                }
                Ok(SortVal::Float(res))
            }
            _ => Err(dax_error("unsupported_semantics")),
        },
        _ => {
            let a = match left {
                SortVal::Int(n) => *n as f64,
                SortVal::Float(f) => *f,
                _ => return Err(dax_error("unsupported_semantics")),
            };
            let b = match right {
                SortVal::Int(n) => *n as f64,
                SortVal::Float(f) => *f,
                _ => return Err(dax_error("unsupported_semantics")),
            };
            let res = match op {
                "add" => a + b,
                "sub" => a - b,
                "mul" => a * b,
                "div" => {
                    if b == 0.0 {
                        return Err(dax_error("unsupported_semantics"));
                    }
                    a / b
                }
                _ => return Err(dax_error("unsupported_semantics")),
            };
            if !res.is_finite() {
                return Err(dax_error("unsupported_semantics"));
            }
            Ok(SortVal::Float(res))
        }
    }
}

fn switch_result_type(node: &Expr, sort: &SortResult) -> Res<Option<String>> {
    if sort.sort == "switch" {
        if let SortVal::DataType(dt) = &sort.val {
            return Ok(dt.clone());
        }
        return Err(dax_error("unsupported_semantics"));
    }
    if node.kind != "literal" {
        return Err(dax_error("unsupported_semantics"));
    }
    if matches!(node.value, ExprVal::Null) {
        Ok(None)
    } else {
        Ok(Some(node.data_type.clone()))
    }
}

pub fn classify_lowered(expr: &Expr) -> Res<(&'static str, bool)> {
    validate_expression(expr)?;

    enum Step<'a> {
        Enter(&'a Expr),
        CombineTemplate {
            sort: &'static str,
            operand: Option<&'a Expr>,
        },
        Combine(&'a Expr, usize),
    }

    let mut stack = vec![Step::Enter(expr)];
    let mut results: Vec<SortResult> = Vec::new();
    let mut blank_arithmetic = false;

    while let Some(step) = stack.pop() {
        match step {
            Step::Enter(node) => match node.kind.as_str() {
                "literal" => {
                    let res = match &node.value {
                        ExprVal::Null => SortResult {
                            sort: "blank",
                            val: SortVal::None,
                        },
                        ExprVal::Bool(_) => SortResult {
                            sort: "boolean",
                            val: SortVal::Bool(()),
                        },
                        ExprVal::Str(s) => SortResult {
                            sort: "text",
                            val: SortVal::Str(s.clone()),
                        },
                        ExprVal::Int(_) | ExprVal::Float(_) => SortResult {
                            sort: "number",
                            val: check_number(&node.value)?,
                        },
                    };
                    results.push(res);
                }
                "field_ref" | "measure_ref" => {
                    results.push(SortResult {
                        sort: "scalar",
                        val: SortVal::None,
                    });
                }
                "agg" => {
                    if node.name == "sum"
                        && let [operand] = node.children.as_slice()
                        && operand.kind == "conditional"
                        && count_indicator(operand)
                    {
                        results.push(SortResult {
                            sort: "numeric_or_blank",
                            val: SortVal::None,
                        });
                        continue;
                    }
                    if node.children.len() != 1
                        || node.children[0].kind != "field_ref"
                        || !matches!(node.name.as_str(), "sum" | "avg" | "min" | "max")
                    {
                        return Err(dax_error("unsupported_semantics"));
                    }
                    let sort = if matches!(node.name.as_str(), "sum" | "avg") {
                        "numeric_or_blank"
                    } else {
                        "scalar"
                    };
                    results.push(SortResult {
                        sort,
                        val: SortVal::None,
                    });
                }
                "conditional" => {
                    if node.children.len() != 3 {
                        return Err(dax_error("unsupported_semantics"));
                    }
                    let tested = blank_tested(&node.children[0]);
                    if let Some(t) = tested {
                        if t.kind == "measure_ref" {
                            if let Some(res) = eval_template_direct(node, t)? {
                                blank_arithmetic = true;
                                results.push(res);
                                continue;
                            }
                        } else {
                            let (when_blank, otherwise) = (&node.children[1], &node.children[2]);
                            if when_blank.is_zero() && otherwise == t {
                                stack.push(Step::CombineTemplate {
                                    sort: "numeric",
                                    operand: None,
                                });
                                stack.push(Step::Enter(t));
                                continue;
                            }
                            let op = if otherwise.kind == "binary" {
                                otherwise.op.as_str()
                            } else {
                                ""
                            };
                            if !matches!(op, "add" | "sub") {
                                return Err(dax_error("unsupported_semantics"));
                            }
                            if when_blank.is_blank()
                                && (blank_guarded(node, op, t, true)
                                    || blank_guarded(node, op, t, false))
                            {
                                stack.push(Step::CombineTemplate {
                                    sort: "numeric_or_blank",
                                    operand: None,
                                });
                                stack.push(Step::Enter(t));
                                continue;
                            }
                            if otherwise.children.len() == 2 {
                                let right = &otherwise.children[1];
                                if right.kind == "conditional"
                                    && otherwise.children[0] == *t
                                    && let Some(operand) =
                                        right.children.first().and_then(blank_tested)
                                    && zero_filled(right, operand)
                                    && blank_guarded(when_blank, op, operand, true)
                                {
                                    let need_op = if operand.kind == "measure_ref" {
                                        None
                                    } else {
                                        Some(operand)
                                    };
                                    stack.push(Step::CombineTemplate {
                                        sort: "numeric_or_blank",
                                        operand: need_op,
                                    });
                                    stack.push(Step::Enter(t));
                                    if let Some(op_expr) = need_op {
                                        stack.push(Step::Enter(op_expr));
                                    }
                                    continue;
                                }
                            }
                            return Err(dax_error("unsupported_semantics"));
                        }
                    }
                    let count = node.children.len();
                    stack.push(Step::Combine(node, count));
                    for child in node.children.iter().rev() {
                        stack.push(Step::Enter(child));
                    }
                }
                _ => {
                    let count = node.children.len();
                    stack.push(Step::Combine(node, count));
                    for child in node.children.iter().rev() {
                        stack.push(Step::Enter(child));
                    }
                }
            },
            Step::CombineTemplate { sort, operand } => {
                let first = results
                    .pop()
                    .ok_or_else(|| dax_error("unsupported_semantics"))?;
                if first.sort != "numeric_or_blank" {
                    return Err(dax_error("unsupported_semantics"));
                }
                if operand.is_some() {
                    let second = results
                        .pop()
                        .ok_or_else(|| dax_error("unsupported_semantics"))?;
                    if second.sort != "numeric_or_blank" {
                        return Err(dax_error("unsupported_semantics"));
                    }
                }
                blank_arithmetic = true;
                results.push(SortResult {
                    sort,
                    val: SortVal::None,
                });
            }
            Step::Combine(node, count) => {
                let start = results.len().saturating_sub(count);
                let sorts = results.split_off(start);
                match node.kind.as_str() {
                    "unary" if node.op == "neg" => {
                        if sorts.len() != 1 || sorts[0].sort != "number" {
                            return Err(dax_error("unsupported_semantics"));
                        }
                        let neg_val = match &sorts[0].val {
                            SortVal::Int(n) => {
                                let neg = -n;
                                if !(WHOLE_MIN..=WHOLE_MAX).contains(&neg) {
                                    return Err(dax_error("unsupported_semantics"));
                                }
                                SortVal::Int(neg)
                            }
                            SortVal::Float(f) => {
                                let neg = -f;
                                if !neg.is_finite() {
                                    return Err(dax_error("unsupported_semantics"));
                                }
                                SortVal::Float(neg)
                            }
                            _ => return Err(dax_error("unsupported_semantics")),
                        };
                        results.push(SortResult {
                            sort: "number",
                            val: neg_val,
                        });
                    }
                    "conditional" => {
                        if sorts.len() != 3 {
                            return Err(dax_error("unsupported_semantics"));
                        }
                        let (cond, res, fb) = (&sorts[0], &sorts[1], &sorts[2]);
                        if !matches!(cond.sort, "boolean" | "predicate")
                            || node.children[1].kind != "literal"
                        {
                            return Err(dax_error("unsupported_semantics"));
                        }
                        let rt = switch_result_type(&node.children[1], res)?;
                        let ft = switch_result_type(&node.children[2], fb)?;
                        if let (Some(a), Some(b)) = (&rt, &ft)
                            && a != b
                        {
                            return Err(dax_error("unsupported_semantics"));
                        }
                        results.push(SortResult {
                            sort: "switch",
                            val: SortVal::DataType(rt.or(ft)),
                        });
                    }
                    "binary" if sorts.len() == 2 => {
                        let (left, right) = (&sorts[0], &sorts[1]);
                        match node.op.as_str() {
                            "eq" => {
                                if !matches!(
                                    node.children[0].kind.as_str(),
                                    "literal" | "field_ref"
                                ) || right.sort != "blank"
                                {
                                    return Err(dax_error("unsupported_semantics"));
                                }
                                results.push(SortResult {
                                    sort: "predicate",
                                    val: SortVal::None,
                                });
                            }
                            "concat" => {
                                let mut combined = String::new();
                                for s in &sorts {
                                    match (&s.sort, &s.val) {
                                        (&"text", SortVal::Str(text)) => combined.push_str(text),
                                        (&"number", SortVal::Int(n)) => {
                                            combined.push_str(&n.to_string())
                                        }
                                        _ => return Err(dax_error("unsupported_semantics")),
                                    }
                                }
                                results.push(SortResult {
                                    sort: "text",
                                    val: SortVal::Str(combined),
                                });
                            }
                            _ => {
                                if left.sort == "number" && right.sort == "number" {
                                    let folded = fold_sort(&node.op, &left.val, &right.val)?;
                                    results.push(SortResult {
                                        sort: "number",
                                        val: folded,
                                    });
                                } else if matches!(node.op.as_str(), "add" | "sub")
                                    && matches!(left.sort, "number" | "numeric")
                                    && matches!(right.sort, "number" | "numeric")
                                {
                                    blank_arithmetic = true;
                                    results.push(SortResult {
                                        sort: "numeric",
                                        val: SortVal::None,
                                    });
                                } else if node.op == "mul"
                                    && matches!(left.sort, "number" | "numeric_or_blank")
                                    && matches!(right.sort, "number" | "numeric_or_blank")
                                {
                                    results.push(SortResult {
                                        sort: "numeric_or_blank",
                                        val: SortVal::None,
                                    });
                                } else {
                                    return Err(dax_error("unsupported_semantics"));
                                }
                            }
                        }
                    }
                    _ => return Err(dax_error("unsupported_semantics")),
                }
            }
        }
    }

    let top = results
        .pop()
        .ok_or_else(|| dax_error("unsupported_semantics"))?;
    Ok((top.sort, blank_arithmetic))
}

fn eval_template_direct(node: &Expr, tested: &Expr) -> Res<Option<SortResult>> {
    let (when_blank, otherwise) = (&node.children[1], &node.children[2]);
    if when_blank.is_zero() && otherwise == tested {
        return Ok(Some(SortResult {
            sort: "numeric",
            val: SortVal::None,
        }));
    }
    let op = if otherwise.kind == "binary" {
        otherwise.op.as_str()
    } else {
        ""
    };
    if !matches!(op, "add" | "sub") {
        return Err(dax_error("unsupported_semantics"));
    }
    if when_blank.is_blank()
        && (blank_guarded(node, op, tested, true) || blank_guarded(node, op, tested, false))
    {
        return Ok(Some(SortResult {
            sort: "numeric_or_blank",
            val: SortVal::None,
        }));
    }
    if otherwise.children.len() != 2 {
        return Err(dax_error("unsupported_semantics"));
    }
    let right = &otherwise.children[1];
    if right.kind != "conditional" || otherwise.children[0] != *tested {
        return Err(dax_error("unsupported_semantics"));
    }
    let Some(operand) = right.children.first().and_then(blank_tested) else {
        return Err(dax_error("unsupported_semantics"));
    };
    if !zero_filled(right, operand) || !blank_guarded(when_blank, op, operand, true) {
        return Err(dax_error("unsupported_semantics"));
    }
    if operand.kind == "measure_ref" {
        return Ok(Some(SortResult {
            sort: "numeric_or_blank",
            val: SortVal::None,
        }));
    }
    let (op_sort, _) = classify_lowered(operand)?;
    if op_sort != "numeric_or_blank" {
        return Err(dax_error("unsupported_semantics"));
    }
    Ok(Some(SortResult {
        sort: "numeric_or_blank",
        val: SortVal::None,
    }))
}

pub fn numeric_measure_costs(
    expressions: &[(String, Option<&Expr>)],
    column_types: &HashMap<(String, String), String>,
    work: &mut Work,
) -> Res<HashMap<String, Option<usize>>> {
    let name_set: HashSet<&str> = expressions.iter().map(|(n, _)| n.as_str()).collect();
    let mut dependents: HashMap<&str, Vec<&str>> = expressions
        .iter()
        .map(|(n, _)| (n.as_str(), Vec::new()))
        .collect();
    let mut waiting: HashMap<&str, usize> =
        expressions.iter().map(|(n, _)| (n.as_str(), 0)).collect();
    let mut expr_map: HashMap<&str, Option<&Expr>> = HashMap::with_capacity(expressions.len());

    for (name, expr_opt) in expressions {
        work.tick()?;
        expr_map.insert(name.as_str(), *expr_opt);
        let mut targets: HashSet<&str> = HashSet::new();
        let mut pending = Vec::new();
        if let Some(expr) = expr_opt {
            pending.push(*expr);
        }
        while let Some(node) = pending.pop() {
            work.tick()?;
            for child in &node.children {
                pending.push(child);
            }
            if node.kind == "measure_ref" {
                targets.insert(node.name.as_str());
            }
        }
        for target in targets {
            if name_set.contains(target) {
                if let Some(list) = dependents.get_mut(target) {
                    list.push(name.as_str());
                }
                if let Some(count) = waiting.get_mut(name.as_str()) {
                    *count += 1;
                }
            }
        }
    }

    let mut costs: HashMap<String, Option<usize>> = HashMap::with_capacity(expressions.len());
    let mut ready: Vec<&str> = waiting
        .iter()
        .filter_map(|(&name, &count)| if count == 0 { Some(name) } else { None })
        .collect();

    while let Some(name) = ready.pop() {
        work.tick()?;
        let cost = match expr_map.get(name).copied().flatten() {
            None => None,
            Some(expr) => numeric_measure_cost(expr, &costs, column_types)?,
        };
        costs.insert(name.to_owned(), cost);
        if let Some(deps) = dependents.get(name) {
            for &dep in deps {
                if let Some(w) = waiting.get_mut(dep) {
                    *w -= 1;
                    if *w == 0 {
                        ready.push(dep);
                    }
                }
            }
        }
    }
    Ok(costs)
}

fn numeric_measure_cost(
    expression: &Expr,
    costs: &HashMap<String, Option<usize>>,
    column_types: &HashMap<(String, String), String>,
) -> Res<Option<usize>> {
    if expression.kind == "measure_ref" {
        return Ok(costs.get(&expression.name).copied().flatten());
    }
    let Ok((sort, _)) = classify_lowered(expression) else {
        return Ok(None);
    };
    if !matches!(sort, "number" | "numeric" | "numeric_or_blank") {
        return Ok(None);
    }
    let mut total = 0usize;
    let mut pending = vec![expression];
    while let Some(node) = pending.pop() {
        for child in &node.children {
            pending.push(child);
        }
        if node.kind == "measure_ref" {
            let Some(Some(cost)) = costs.get(&node.name) else {
                return Ok(None);
            };
            total = total.saturating_add(*cost);
        } else {
            total = total.saturating_add(1);
        }
        if node.kind == "literal" && matches!(node.value, ExprVal::Float(_)) {
            return Ok(None);
        }
        if node.kind == "agg" {
            let Some(field) = node.children.first() else {
                return Ok(None);
            };
            if node.name != "sum"
                || field.entity.is_empty()
                || column_types
                    .get(&(field.entity.clone(), field.name.clone()))
                    .map(String::as_str)
                    != Some("integer")
            {
                return Ok(None);
            }
        }
        if total > MAX_VISITS {
            return Ok(None);
        }
    }
    Ok(Some(total))
}

fn quoted_name(chars: &[char], idx: &mut usize, close: char) -> Option<String> {
    let mut out = String::new();
    loop {
        *idx += 1;
        let current = *chars.get(*idx)?;
        if current == close {
            *idx += 1;
            if chars.get(*idx) != Some(&close) {
                break;
            }
        }
        out.push(current);
    }
    (!out.is_empty()).then_some(out)
}

pub fn column_reference(text: &str) -> Option<(String, String)> {
    let chars: Vec<char> = text.chars().collect();
    let mut idx = 0usize;
    while idx < chars.len() && is_py_space(chars[idx]) {
        idx += 1;
    }
    let table = if chars.get(idx) == Some(&'\'') {
        quoted_name(&chars, &mut idx, '\'')?
    } else if chars
        .get(idx)
        .is_some_and(|c| c.is_ascii_alphabetic() || *c == '_')
    {
        let mut out = String::new();
        while idx < chars.len()
            && (chars[idx].is_ascii_alphanumeric() || chars[idx] == '_' || chars[idx] == ' ')
        {
            out.push(chars[idx]);
            idx += 1;
        }
        out
    } else {
        return None;
    };

    while idx < chars.len() && is_py_space(chars[idx]) {
        idx += 1;
    }
    if chars.get(idx) != Some(&'[') {
        return None;
    }
    let column = quoted_name(&chars, &mut idx, ']')?;
    chars[idx..]
        .iter()
        .all(|c| is_py_space(*c))
        .then_some((table, column))
}

fn after_quoted(bytes: &[u8], start: usize) -> Option<usize> {
    let close = match bytes[start] {
        quote @ (b'"' | b'\'') => quote,
        b'[' => b']',
        _ => return None,
    };
    let mut index = start + 1;
    while index < bytes.len() {
        if bytes[index] == close {
            if bytes.get(index + 1) != Some(&close) {
                return Some(index + 1);
            }
            index += 1;
        }
        index += 1;
    }
    Some(index)
}

fn closes_at_end(bytes: &[u8]) -> bool {
    let mut depth = 0usize;
    let mut index = 0usize;
    while index < bytes.len() {
        if let Some(next) = after_quoted(bytes, index) {
            index = next;
            continue;
        }
        index += 1;
        match bytes[index - 1] {
            b'(' => depth += 1,
            b')' if depth == 1 => return index == bytes.len(),
            b')' => depth -= 1,
            _ => {}
        }
    }
    false
}

pub fn split_dax_arguments(text: &str) -> Vec<String> {
    let mut parts = Vec::new();
    let bytes = text.as_bytes();
    let mut start = 0usize;
    let mut paren = 0usize;
    let mut brace = 0usize;
    let mut index = 0usize;

    while index < bytes.len() {
        if let Some(next) = after_quoted(bytes, index) {
            index = next;
            continue;
        }
        match bytes[index] {
            b'(' => paren += 1,
            b')' => paren = paren.saturating_sub(1),
            b'{' => brace += 1,
            b'}' => brace = brace.saturating_sub(1),
            b',' if paren == 0 && brace == 0 => {
                parts.push(strip(&text[start..index]).to_owned());
                start = index + 1;
            }
            _ => {}
        }
        index += 1;
    }
    let tail = strip(&text[start..]);
    if !tail.is_empty() || !parts.is_empty() {
        parts.push(tail.to_owned());
    }
    parts
}

pub fn dax_function(text: &str) -> Option<(String, Vec<String>)> {
    let trimmed = strip(text);
    let bytes = trimmed.as_bytes();
    if bytes.is_empty() || !bytes[0].is_ascii_alphabetic() {
        return None;
    }
    let mut idx = 1usize;
    while idx < bytes.len()
        && (bytes[idx].is_ascii_alphanumeric() || bytes[idx] == b'_' || bytes[idx] == b'.')
    {
        idx += 1;
    }
    let name = trimmed[..idx].to_ascii_uppercase();
    let rest = &trimmed[idx..];
    let after_ws = rest.trim_start_matches(is_py_space);
    if !after_ws.starts_with('(') || !closes_at_end(after_ws.as_bytes()) {
        return None;
    }
    let inner = &after_ws[1..after_ws.len() - 1];
    Some((name, split_dax_arguments(inner)))
}

pub fn average_elapsed_days(
    text: &str,
    dates: &std::collections::HashSet<(String, String)>,
) -> Option<Expr> {
    let (outer, args) = dax_function(text)?;
    let [owner, body] = args.as_slice() else {
        return None;
    };
    let (inner, args) = dax_function(body)?;
    let [start, end, unit] = args.as_slice() else {
        return None;
    };
    if outer != "AVERAGEX" || inner != "DATEDIFF" || !unit.eq_ignore_ascii_case("DAY") {
        return None;
    }
    let (table, _) = column_reference(&format!("{owner}[column]"))?;
    let mut days = Expr {
        kind: "func".into(),
        name: "date_diff".into(),
        ..Expr::blank()
    };
    for arg in [start, end] {
        let key = column_reference(arg)?;
        if key.0 != table || !dates.contains(&key) {
            return None;
        }
        days.children.push(Expr {
            kind: "field_ref".into(),
            entity: key.0,
            name: key.1,
            ..Expr::blank()
        });
    }
    Some(Expr {
        kind: "agg".into(),
        name: "avg".into(),
        children: vec![days],
        ..Expr::blank()
    })
}

pub fn dax_string_literal(text: &str) -> Option<String> {
    let value = strip(text);
    if value.len() < 2 || !value.starts_with('"') || !value.ends_with('"') {
        return None;
    }
    Some(value[1..value.len() - 1].replace("\"\"", "\""))
}

fn is_number_token(text: &str, tables: &Tables) -> bool {
    let mut chars = text.chars().peekable();
    if matches!(chars.peek(), Some('+' | '-')) {
        chars.next();
    }
    let mut int_digits = 0usize;
    while let Some(&c) = chars.peek() {
        if tables.ascii_digit(c).is_some() {
            int_digits += 1;
            chars.next();
        } else {
            break;
        }
    }
    if chars.peek() == Some(&'.') {
        chars.next();
        let mut frac_digits = 0usize;
        while let Some(&c) = chars.peek() {
            if tables.ascii_digit(c).is_some() {
                frac_digits += 1;
                chars.next();
            } else {
                break;
            }
        }
        if int_digits == 0 && frac_digits == 0 {
            return false;
        }
    } else if int_digits == 0 {
        return false;
    }
    chars.next().is_none()
}

pub fn literal_type(text: &str, tables: &Tables) -> Option<&'static str> {
    let token = strip(text);
    if dax_string_literal(token).is_some() {
        return Some("string");
    }
    let upper = token.to_ascii_uppercase();
    if matches!(upper.as_str(), "TRUE" | "FALSE" | "TRUE()" | "FALSE()") {
        return Some("boolean");
    }
    if is_number_token(token, tables) {
        return Some(if token.contains('.') {
            "decimal"
        } else {
            "integer"
        });
    }
    None
}

pub fn table_constructor_value_type(text: &str, tables: &Tables) -> Option<&'static str> {
    let value = strip(text);
    if !(value.starts_with('{') && value.ends_with('}')) {
        return None;
    }
    let items = split_dax_arguments(&value[1..value.len() - 1]);
    let mut inferred: HashSet<&'static str> = HashSet::new();
    for item in items {
        if let Some(dt) = literal_type(&item, tables) {
            inferred.insert(dt);
        }
    }
    if inferred.len() == 1 {
        inferred.into_iter().next()
    } else {
        None
    }
}

pub fn lookup_field_type(
    known_types: &HashMap<(String, String), String>,
    table: &str,
    column: &str,
    tables: &Tables,
) -> Res<Option<String>> {
    if let Some(exact) = known_types.get(&(table.to_owned(), column.to_owned())) {
        return Ok(Some(exact.clone()));
    }
    let table_cf = tables.casefold(table)?;
    let col_cf = tables.casefold(column)?;
    let mut matches = Vec::new();
    for ((entity_name, field_name), data_type) in known_types {
        if tables.casefold(entity_name)? == table_cf && tables.casefold(field_name)? == col_cf {
            matches.push(data_type.clone());
        }
    }
    if matches.len() == 1 {
        Ok(matches.into_iter().next())
    } else {
        Ok(None)
    }
}

pub fn infer_dax_value_type(
    expression: &str,
    known_types: &HashMap<(String, String), String>,
    table_source: &str,
    tables: &Tables,
) -> Res<Option<String>> {
    let mut averaged = false;
    let found = argument_type(expression, known_types, table_source, tables, &mut averaged)?;
    Ok(if averaged && found.as_deref() == Some("integer") {
        Some("decimal".to_owned())
    } else {
        found
    })
}

fn argument_type(
    expression: &str,
    known_types: &HashMap<(String, String), String>,
    table_source: &str,
    tables: &Tables,
    averaged: &mut bool,
) -> Res<Option<String>> {
    let mut current = expression.to_owned();
    for _ in 0..MAX_TREE_DEPTH {
        let text = strip(&current);
        if let Some((table, column)) = column_reference(text) {
            return lookup_field_type(known_types, &table, &column, tables);
        }
        if let Some(lit) = literal_type(text, tables) {
            return Ok(Some(lit.to_owned()));
        }
        if tables.casefold(text)? == "[value]" && !table_source.is_empty() {
            return Ok(table_constructor_value_type(table_source, tables).map(str::to_owned));
        }
        let Some((name, args)) = dax_function(text) else {
            return Ok(None);
        };
        if matches!(
            name.as_str(),
            "COUNT" | "COUNTA" | "COUNTAX" | "COUNTBLANK" | "COUNTROWS" | "DISTINCTCOUNT" | "RANKX"
        ) {
            return Ok(Some("integer".to_owned()));
        }
        if matches!(name.as_str(), "CALCULATE" | "CALCULATETABLE") && !args.is_empty() {
            current = args[0].clone();
            continue;
        }
        if matches!(
            name.as_str(),
            "SUM"
                | "AVERAGE"
                | "AVERAGEX"
                | "MIN"
                | "MAX"
                | "MINX"
                | "MAXX"
                | "VALUES"
                | "SELECTEDVALUE"
        ) && !args.is_empty()
        {
            *averaged |= name.starts_with("AVERAGE");
            let target = if name.ends_with('X') && args.len() > 1 {
                &args[args.len() - 1]
            } else {
                &args[0]
            };
            current = target.clone();
            continue;
        }
        if matches!(
            name.as_str(),
            "DIVIDE" | "PERCENTILEX.INC" | "PERCENTILEX.EXC"
        ) {
            return Ok(Some("decimal".to_owned()));
        }
        if matches!(name.as_str(), "DATE" | "DATEVALUE" | "EDATE" | "EOMONTH") {
            return Ok(Some("date".to_owned()));
        }
        if matches!(
            name.as_str(),
            "YEAR" | "MONTH" | "DAY" | "WEEKDAY" | "WEEKNUM"
        ) {
            return Ok(Some("integer".to_owned()));
        }
        return Ok(None);
    }
    Ok(None)
}

pub fn calculated_table_aliases(expression: &str) -> (HashMap<String, String>, String) {
    let Some((name, args)) = dax_function(expression) else {
        return (HashMap::new(), String::new());
    };
    if !matches!(name.as_str(), "SELECTCOLUMNS" | "ADDCOLUMNS" | "SUMMARIZE") || args.is_empty() {
        return (HashMap::new(), args.into_iter().next().unwrap_or_default());
    }
    let mut aliases = HashMap::new();
    let mut index = 1usize;
    while index + 1 < args.len() {
        if let Some(alias) = dax_string_literal(&args[index]) {
            aliases.insert(alias, args[index + 1].clone());
            index += 2;
        } else {
            index += 1;
        }
    }
    (aliases, args[0].clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn inferred(expression: &str) -> Option<String> {
        let tables = Tables {
            fold: HashMap::new(),
            lower: HashMap::new(),
            escapes: HashMap::new(),
            digits: HashMap::new(),
        };
        let known = [("Qty", "integer"), ("Day", "date")]
            .map(|(name, kind)| (("Sales".to_owned(), name.to_owned()), kind.to_owned()));
        infer_dax_value_type(expression, &known.into(), "", &tables)
            .unwrap_or_else(|_| panic!("{expression} must be readable"))
    }

    #[test]
    fn only_a_whole_call_lends_its_type_and_averages_of_whole_numbers_are_decimal() {
        for (expression, expected) in [
            ("COUNTROWS(A) / COUNTROWS(B)", None),
            ("COUNTROWS(A)", Some("integer")),
            ("COUNTROWS(FILTER(A, A[x)] = \")\"))", Some("integer")),
            ("MAX(Sales[Qty])", Some("integer")),
            ("AVERAGE(Sales[Qty])", Some("decimal")),
            ("CALCULATE(AVERAGEX(Sales, Sales[Qty]))", Some("decimal")),
            ("AVERAGE(Sales[Day])", Some("date")),
        ] {
            assert_eq!(inferred(expression).as_deref(), expected, "{expression}");
        }
    }

    #[test]
    fn a_doubled_bracket_is_part_of_the_column_name() {
        assert_eq!(
            column_reference("Sales[Net]]Gross]"),
            Some(("Sales".to_owned(), "Net]Gross".to_owned()))
        );
        assert_eq!(
            column_reference(" 'It''s' [Col A] "),
            Some(("It's".to_owned(), "Col A".to_owned()))
        );
        for text in ["Sales[A]B]", "Sales[A]]", "Sales[]]", "Sales[]", "''[A]"] {
            assert_eq!(column_reference(text), None, "{text}");
        }
        assert_eq!(
            split_dax_arguments("Sales[Net]], (Gross], 1"),
            ["Sales[Net]], (Gross]", "1"]
        );
    }
}
