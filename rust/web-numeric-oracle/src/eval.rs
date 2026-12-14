use crate::isodate::iso_year_month;
use crate::py::{
    CmpOp, EMPTY_LIST, Exc, HKey, Py, R, arith, comparable, field, field_or, get_attr, get_attr_or,
    hkey, hkeys, is_num, normalize_date, or_empty_str, owned, py, py_abs, py_cmp, py_eq,
    py_extreme, py_index, py_int, py_iter, py_len, py_median, py_neg, py_str, py_strip, py_sum,
    repr, repr_list, repr_text, repr_tuple, str_key, true_div,
};
use crate::regex_compat::{self, PyRegex};
use dataviz_pycompat::{py_lower, py_upper};
use serde_json::{Map, Value, json};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

pub const TOLERANCE_RELATIVE: f64 = 1e-9;
pub const TOLERANCE_ABSOLUTE: f64 = 1e-8;
pub const CAUSA_NO_MEASURE: &str = "no_measure";
pub const CAUSA_TABLE_CALC: &str = "table_calc_unsupported";
pub const CAUSA_DATASET: &str = "dataset_unavailable";
pub const CAUSA_LIMITED: &str = "limited_query";
pub const CAUSA_GROUP_BY: &str = "computed_group_by_unsupported";
pub const CAUSA_FILTER: &str = "computed_filter_unsupported";
pub const CAUSA_FILTER_OP: &str = "unsupported_filter_op";
pub const CAUSA_FORECAST: &str = "forecast_unsupported";
pub const CAUSA_RUNTIME_RESULT: &str = "missing_runtime_result";
pub const CAUSA_NO_VALUES: &str = "no_values_checked";

const MAX_DEPTH: usize = 32;
const MAX_GROUP_DEPTH: usize = 400;
const MAX_DIFFERENCES: usize = 25;
const FILTER_OPS: [&str; 16] = [
    "eq",
    "ne",
    "neq",
    "in",
    "not_in",
    "lt",
    "lte",
    "gt",
    "gte",
    "between",
    "contains",
    "not_contains",
    "starts_with",
    "ends_with",
    "is_null",
    "is_not_null",
];
const SELECT_KINDS: [&str; 6] = [
    "measure_ref",
    "agg",
    "binary",
    "conditional",
    "literal",
    "unary",
];

type Row<'a> = &'a Map<String, Value>;
type Eval<'a> = (Py<'a>, Option<String>);
type Out<'a> = R<Eval<'a>>;

fn ok(value: Py<'_>) -> Out<'_> {
    Ok((value, None))
}

fn why<'a>(message: impl Into<String>) -> Out<'a> {
    Ok((Py::None, Some(message.into())))
}

fn member_of(value: &Py, options: &[&str]) -> R<bool> {
    if !value.is_hashable() {
        return Err(Exc::Type);
    }
    Ok(value.as_str().is_some_and(|text| options.contains(&text)))
}

pub struct Verdict {
    pub visual_id: String,
    pub page: String,
    pub kind: String,
    pub status: &'static str,
    pub cause: Option<String>,
    pub limitations: Vec<String>,
    pub checked_values: usize,
    pub groups: usize,
    pub differences: Vec<String>,
    pub detail: String,
}

impl Verdict {
    fn new(head: &(String, String, String), status: &'static str, cause: Option<String>) -> Self {
        Verdict {
            visual_id: head.0.clone(),
            page: head.1.clone(),
            kind: head.2.clone(),
            status,
            cause,
            limitations: Vec::new(),
            checked_values: 0,
            groups: 0,
            differences: Vec::new(),
            detail: String::new(),
        }
    }

    fn blocked(head: &(String, String, String), cause: impl Into<String>) -> Self {
        Verdict::new(head, "not_evaluable", Some(cause.into()))
    }

    pub fn to_json(&self, with_detail: bool) -> Value {
        let mut out = json!({
            "visual_id": self.visual_id,
            "page": self.page,
            "kind": self.kind,
            "status": self.status,
            "cause": self.cause,
            "limitations": self.limitations,
            "checked_values": self.checked_values,
            "groups": self.groups,
            "differences": self.differences,
        });
        if with_detail && let Value::Object(map) = &mut out {
            map.insert("detail".to_owned(), Value::String(self.detail.clone()));
        }
        out
    }
}

type LodPartition<'a> = Result<HashMap<Vec<HKey>, Vec<Row<'a>>>, String>;

struct RowEval<'a> {
    calc_fields: HashMap<String, &'a Value>,
    parameters: HashMap<String, Py<'a>>,
    row_measures: HashMap<String, &'a Value>,
    rows: Vec<Row<'a>>,
    lod_cache: RefCell<HashMap<(usize, Vec<HKey>), Eval<'a>>>,
    lod_partitions: RefCell<HashMap<usize, LodPartition<'a>>>,
    regex_cache: RefCell<HashMap<String, Rc<PyRegex>>>,
}

impl<'a> RowEval<'a> {
    fn value(&self, expr: &Py<'a>, row: Row<'a>, depth: usize) -> Out<'a> {
        if depth > MAX_DEPTH {
            return why("profundidad de recursión excedida en campos calculados");
        }
        let Py::Dict(map) = expr else {
            return why("expresión no es un objeto");
        };
        self.uncached(map, row, depth)
    }

    fn field_ref(&self, name: &Py<'a>, row: Row<'a>, depth: usize) -> Out<'a> {
        let Some(name) = name.as_str().filter(|text| !text.is_empty()) else {
            return why("field_ref sin nombre");
        };
        if let Some(found) = row.get(name) {
            return ok(py(found));
        }
        if let Some(calc) = self.calc_fields.get(name) {
            return self.value(&py(calc), row, depth + 1);
        }
        why(format!("campo ausente en datos: {}", repr_text(name)))
    }

    fn uncached(&self, expr: Row<'a>, row: Row<'a>, depth: usize) -> Out<'a> {
        let kind = field(expr, "kind");
        match kind.as_str() {
            Some("literal") => ok(field(expr, "value")),
            Some("field_ref") => self.field_ref(&field(expr, "name"), row, depth),
            Some("parameter_ref") => {
                let name = field(expr, "name");
                match str_key(&name)?.and_then(|key| self.parameters.get(key)) {
                    Some(found) => ok(found.clone()),
                    None => why(format!("parámetro sin valor: {}", repr(&name))),
                }
            }
            Some("measure_ref") => {
                let name = field(expr, "name");
                match self.row_measures.get(&py_str(&name)) {
                    Some(inner) => self.value(&py(inner), row, depth + 1),
                    None => why(format!("medida sin valor por fila: {}", repr(&name))),
                }
            }
            Some("set_membership") => self.set_membership(expr, row, depth),
            Some("lod") => self.lod_value(expr, row, depth + 1),
            Some("unary") => {
                let child = match expr.get("children") {
                    None => Py::None,
                    Some(children) => py_index(&py(children), 0)?,
                };
                let (operand, reason) = self.value(&child, row, depth + 1)?;
                if reason.is_some() {
                    return Ok((Py::None, reason));
                }
                let negated = py_neg(&operand)?;
                let op = field(expr, "op");
                let reason =
                    (!op.eq_str("neg")).then(|| format!("unario no soportado: {}", repr(&op)));
                Ok((negated, reason))
            }
            Some("binary") => {
                let children = field_or(expr, "children", EMPTY_LIST);
                if py_len(&children)? != 2 {
                    return why("binary sin dos hijos");
                }
                let (left, reason) = self.value(&py_index(&children, 0)?, row, depth + 1)?;
                if reason.is_some() {
                    return Ok((Py::None, reason));
                }
                let (right, reason) = self.value(&py_index(&children, 1)?, row, depth + 1)?;
                if reason.is_some() {
                    return Ok((Py::None, reason));
                }
                binary_value(&field(expr, "op"), left, right)
            }
            Some("conditional") => {
                let children = field_or(expr, "children", EMPTY_LIST);
                if py_len(&children)? != 3 {
                    return why("conditional sin tres hijos");
                }
                let (condition, reason) = self.value(&py_index(&children, 0)?, row, depth + 1)?;
                if reason.is_some() {
                    return Ok((Py::None, reason));
                }
                let Py::Bool(condition) = condition else {
                    return why("condición no booleana");
                };
                let branch = py_index(&children, if condition { 1 } else { 2 })?;
                self.value(&branch, row, depth + 1)
            }
            Some("func") => self.func_value(expr, row, depth),
            Some("lookup_map") => self.lookup_map(expr, row, depth),
            _ => why(format!(
                "expresión no evaluable por fila: kind={}",
                repr(&kind)
            )),
        }
    }

    fn set_membership(&self, expr: Row<'a>, row: Row<'a>, depth: usize) -> Out<'a> {
        let set_name = or_empty_str(&field(expr, "name"));
        let target = or_empty_str(&field(expr, "entity"));
        let Some(members) = self.parameters.get(&set_name) else {
            return why(format!(
                "set sin miembros declarados: {}",
                repr_text(&set_name)
            ));
        };
        let Py::List(members) = members else {
            return why(format!(
                "set con valor no enumerable: {}",
                repr_text(&set_name)
            ));
        };
        let source = if let Some(found) = row.get(&target) {
            py(found)
        } else {
            let Some(calc) = self.calc_fields.get(&target) else {
                return why(format!(
                    "campo de set ausente en datos: {}",
                    repr_text(&target)
                ));
            };
            let (source, reason) = self.value(&py(calc), row, depth + 1)?;
            if reason.is_some() {
                return Ok((Py::None, reason));
            }
            source
        };
        let hit = members.iter().any(|member| py_eq(&py(member), &source));
        ok(if hit { Py::Bool(true) } else { Py::None })
    }

    fn lookup_map(&self, expr: Row<'a>, row: Row<'a>, depth: usize) -> Out<'a> {
        let (source, reason) = if depth + 1 > MAX_DEPTH {
            (
                Py::None,
                Some("profundidad de recursión excedida en campos calculados".to_owned()),
            )
        } else {
            self.field_ref(&field(expr, "name"), row, depth + 1)?
        };
        if reason.is_some() {
            return Ok((Py::None, reason));
        }
        let Py::Dict(mapping) = field(expr, "value") else {
            return why("lookup_map sin diccionario");
        };
        let key = normalize_date(source.clone());
        for candidate in [source, key] {
            if let Some(found) = str_key(&candidate)?.and_then(|text| mapping.get(text)) {
                return ok(py(found));
            }
        }
        ok(Py::None)
    }

    fn regex(&self, pattern: &str) -> R<Rc<PyRegex>> {
        if let Some(found) = self.regex_cache.borrow().get(pattern) {
            return Ok(Rc::clone(found));
        }
        let compiled = Rc::new(regex_compat::compile(pattern)?);
        self.regex_cache
            .borrow_mut()
            .insert(pattern.to_owned(), Rc::clone(&compiled));
        Ok(compiled)
    }

    fn func_value(&self, expr: Row<'a>, row: Row<'a>, depth: usize) -> Out<'a> {
        let name = field(expr, "name");
        let mut args: Vec<Py<'a>> = Vec::new();
        for child in py_iter(&field_or(expr, "children", EMPTY_LIST))? {
            let (value, reason) = self.value(&child, row, depth + 1)?;
            if reason.is_some() {
                return Ok((Py::None, reason));
            }
            args.push(value);
        }
        let first = || args.first().ok_or(Exc::Index);
        match name.as_str() {
            Some("coalesce") => ok(args
                .iter()
                .find(|value| !value.is_none())
                .cloned()
                .unwrap_or(Py::None)),
            Some("contains") => {
                if args.len() == 2 {
                    let needle = py_lower(&py_str(&args[1]));
                    let haystack = py_lower(&or_empty_str(&args[0]));
                    ok(Py::Bool(haystack.contains(&needle)))
                } else {
                    why("contains requiere dos argumentos")
                }
            }
            Some("length") => ok(match first()? {
                Py::Str(text) => Py::Float(text.chars().count() as f64),
                Py::List(items) => Py::Float(items.len() as f64),
                _ => Py::None,
            }),
            Some("lower") => ok(owned(py_lower(&py_str(first()?)))),
            Some("upper") => ok(owned(py_upper(&py_str(first()?)))),
            Some("trim") => ok(owned(py_strip(&py_str(first()?)).to_owned())),
            Some("abs") => ok(py_abs(first()?)?),
            Some("to_string") => ok(owned(py_str(first()?))),
            Some("split") if !args.is_empty() => {
                let separator = args.get(1).map_or_else(|| " ".to_owned(), py_str);
                if separator.is_empty() {
                    return Err(Exc::ValueErr);
                }
                let source = py_str(&args[0]);
                let parts: Vec<&str> = source.split(separator.as_str()).collect();
                let index = match args.get(2) {
                    Some(value) => py_int(value)?.saturating_sub(1),
                    None => 0,
                };
                let picked = usize::try_from(index)
                    .ok()
                    .and_then(|position| parts.get(position));
                ok(picked.map_or(Py::None, |part| owned((*part).to_owned())))
            }
            Some("replace") if args.len() == 3 => ok(owned(
                py_str(&args[0]).replace(py_str(&args[1]).as_str(), py_str(&args[2]).as_str()),
            )),
            Some("regexp_extract") if args.len() == 2 => {
                let compiled = self.regex(&py_str(&args[1]))?;
                ok(compiled.search(&py_str(&args[0]))?.map_or(Py::None, owned))
            }
            Some("regexp_replace") if args.len() == 3 => {
                let compiled = self.regex(&py_str(&args[1]))?;
                ok(owned(
                    compiled.substitute(&py_str(&args[2]), &py_str(&args[0]))?,
                ))
            }
            _ => why(format!(
                "función no soportada por el oráculo: {}",
                repr(&name)
            )),
        }
    }

    fn aggregate_rows(&self, expr: &Py<'a>, rows: &[Row<'a>], depth: usize) -> Out<'a> {
        let kind = get_attr(expr, "kind")?;
        if !kind.eq_str("agg") {
            return why("LOD requiere una agregaci?n como primer hijo");
        }
        let children = get_attr_or(expr, "children", EMPTY_LIST)?;
        if py_len(&children)? != 1 {
            return why("agg LOD sin un hijo");
        }
        let child = py_index(&children, 0)?;
        let mut values = Vec::with_capacity(rows.len());
        for candidate in rows {
            let (value, reason) = self.value(&child, candidate, depth + 1)?;
            if reason.is_some() {
                return Ok((Py::None, reason));
            }
            values.push(value);
        }
        let name = get_attr(expr, "name")?;
        let nonblank: Vec<Py<'a>> = values
            .into_iter()
            .filter(|value| !value.is_none())
            .collect();
        if name.eq_str("count") {
            return ok(Py::Float(nonblank.len() as f64));
        }
        if name.eq_str("count_distinct") {
            return ok(Py::Float(distinct_reprs(&nonblank) as f64));
        }
        if member_of(&name, &["min", "max"])? {
            if nonblank.is_empty() {
                return ok(Py::Float(f64::NAN));
            }
            let normalized: Vec<Py<'a>> = nonblank.into_iter().map(normalize_date).collect();
            let op = if name.eq_str("min") {
                CmpOp::Lt
            } else {
                CmpOp::Gt
            };
            let mut current = normalized[0].clone();
            for item in &normalized[1..] {
                if py_cmp(item, &current, op)? {
                    current = item.clone();
                }
            }
            return ok(current);
        }
        let numeric: Vec<f64> = nonblank
            .iter()
            .filter_map(|value| value.num().map(crate::py::Num::to_f64))
            .collect();
        if numeric.len() != nonblank.len() {
            return why("agregaci?n LOD num?rica sobre valores no num?ricos");
        }
        match name.as_str() {
            Some("sum") => ok(Py::Float(if numeric.is_empty() {
                f64::NAN
            } else {
                py_sum(&numeric)
            })),
            Some("avg") => ok(Py::Float(if numeric.is_empty() {
                f64::NAN
            } else {
                py_sum(&numeric) / numeric.len() as f64
            })),
            Some("median") => ok(Py::Float(if numeric.is_empty() {
                f64::NAN
            } else {
                py_median(&numeric)?
            })),
            _ => why(format!("agregaci?n LOD no soportada: {}", repr(&name))),
        }
    }

    fn lod_partition_rows(
        &self,
        expr_id: usize,
        dimensions: &[Py<'a>],
        key_hkeys: &[HKey],
        depth: usize,
    ) -> R<Result<Vec<Row<'a>>, String>> {
        if let Some(cached) = self.lod_partitions.borrow().get(&expr_id) {
            return Ok(match cached {
                Ok(partitions) => Ok(partitions.get(key_hkeys).cloned().unwrap_or_default()),
                Err(reason) => Err(reason.clone()),
            });
        }
        let mut partitions: HashMap<Vec<HKey>, Vec<Row<'a>>> = HashMap::new();
        for candidate in &self.rows {
            let mut candidate_values = Vec::with_capacity(dimensions.len());
            for dimension in dimensions {
                let (actual, reason) = self.value(dimension, candidate, depth + 1)?;
                if let Some(reason) = reason {
                    self.lod_partitions
                        .borrow_mut()
                        .insert(expr_id, Err(reason.clone()));
                    return Ok(Err(reason));
                }
                candidate_values.push(normalize_date(actual));
            }
            if candidate_values.iter().any(Py::is_nan) {
                continue;
            }
            let candidate_key = hkeys(&candidate_values)?;
            partitions
                .entry(candidate_key)
                .or_default()
                .push(*candidate);
        }
        let matched = partitions.get(key_hkeys).cloned().unwrap_or_default();
        self.lod_partitions
            .borrow_mut()
            .insert(expr_id, Ok(partitions));
        Ok(Ok(matched))
    }

    fn lod_value(&self, expr: Row<'a>, row: Row<'a>, depth: usize) -> Out<'a> {
        let name = field(expr, "name");
        if !name.eq_str("fixed") {
            return why(format!("LOD por fila no soportado: {}", repr(&name)));
        }
        let children = field_or(expr, "children", EMPTY_LIST);
        if !children.truthy() {
            return why("LOD FIXED sin expresi?n agregada");
        }
        let head = py_index(&children, 0)?;
        if !matches!(head, Py::Dict(_)) {
            return why("LOD FIXED sin expresi?n agregada");
        }
        let Py::List(items) = children else {
            return Err(Exc::Type);
        };
        let dimensions: Vec<Py<'a>> = items[1..].iter().map(py).collect();
        let mut key_values = Vec::with_capacity(dimensions.len());
        for dimension in &dimensions {
            let (value, reason) = self.value(dimension, row, depth + 1)?;
            if reason.is_some() {
                return Ok((Py::None, reason));
            }
            key_values.push(normalize_date(value));
        }
        let expr_id = std::ptr::from_ref(expr) as usize;
        let key_hkeys = hkeys(&key_values)?;
        let cache_key = (expr_id, key_hkeys.clone());
        if let Some(found) = self.lod_cache.borrow().get(&cache_key) {
            return Ok(found.clone());
        }
        let candidates = match self.lod_partition_rows(expr_id, &dimensions, &key_hkeys, depth)? {
            Ok(rows) => rows,
            Err(reason) => {
                let result = (Py::None, Some(reason));
                self.lod_cache
                    .borrow_mut()
                    .insert(cache_key, result.clone());
                return Ok(result);
            }
        };
        let result = self.aggregate_rows(&head, &candidates, depth + 1)?;
        self.lod_cache
            .borrow_mut()
            .insert(cache_key, result.clone());
        Ok(result)
    }
}

fn distinct_reprs(values: &[Py]) -> usize {
    values
        .iter()
        .map(|value| repr(&normalize_date(value.clone())))
        .collect::<HashSet<String>>()
        .len()
}

fn binary_value<'a>(op: &Py, left: Py<'a>, right: Py<'a>) -> Out<'a> {
    let numbers = left.num().zip(right.num());
    match op.as_str() {
        Some("add") => {
            if let (Py::Str(a), Py::Str(b)) = (&left, &right) {
                return ok(owned(format!("{a}{b}")));
            }
            match numbers {
                Some((a, b)) => ok(arith("add", a, b)?),
                None => why("add no numérico"),
            }
        }
        Some(name @ ("sub" | "mul")) => match numbers {
            Some((a, b)) => ok(arith(name, a, b)?),
            None => why(format!("{name} no numérico")),
        },
        Some("div") => match numbers {
            Some((a, b)) => {
                if right.truthy() {
                    ok(true_div(a, b)?)
                } else {
                    ok(Py::Float(f64::NAN))
                }
            }
            None => why("div no numérico"),
        },
        Some(name @ ("eq" | "ne" | "lt" | "le" | "gt" | "ge")) => {
            let (left, right) = comparable(left, right);
            let equal = py_eq(&left, &right);
            let lt = py_cmp(&left, &right, CmpOp::Lt)?;
            let le = py_cmp(&left, &right, CmpOp::Le)?;
            let gt = py_cmp(&left, &right, CmpOp::Gt)?;
            let ge = py_cmp(&left, &right, CmpOp::Ge)?;
            ok(Py::Bool(match name {
                "eq" => equal,
                "ne" => !equal,
                "lt" => lt,
                "le" => le,
                "gt" => gt,
                _ => ge,
            }))
        }
        Some("and") => ok(Py::Bool(left.truthy() && right.truthy())),
        Some("or") => ok(Py::Bool(left.truthy() || right.truthy())),
        _ => why(format!("operador binario no soportado: {}", repr(op))),
    }
}

struct GroupEval<'a, 'e> {
    metrics: &'e HashMap<String, &'a Value>,
    row_eval: &'e RowEval<'a>,
    group_fields: Vec<String>,
    partition_size: usize,
}

impl<'a> GroupEval<'a, '_> {
    fn value(&self, expr: &Py<'a>, rows: &[Row<'a>], seen: &[HKey], depth: usize) -> Out<'a> {
        if depth > MAX_GROUP_DEPTH {
            return Err(Exc::Unsupported("recursion"));
        }
        let Py::Dict(map) = expr else {
            return why("expresión no es un objeto");
        };
        let kind = field(map, "kind");
        match kind.as_str() {
            Some("literal") => return ok(field(map, "value")),
            Some("parameter_ref") => {
                let name = field(map, "name");
                return match str_key(&name)?.and_then(|key| self.row_eval.parameters.get(key)) {
                    Some(found) => ok(found.clone()),
                    None => why(format!("parámetro sin valor: {}", repr(&name))),
                };
            }
            Some("measure_ref") => {
                let name = field(map, "name");
                let key = hkey(&name)?;
                if seen.contains(&key) {
                    return why(format!("ciclo de measure_ref: {}", repr(&name)));
                }
                let metric = name.as_str().and_then(|text| self.metrics.get(text));
                let Some(Value::Object(metric)) = metric else {
                    return why(format!("medida no declarada: {}", repr(&name)));
                };
                let mut next = seen.to_vec();
                next.push(key);
                return self.value(&field(metric, "expression"), rows, &next, depth + 1);
            }
            Some("agg") => return self.agg_value(map, rows),
            Some("window") if field(map, "name").eq_str("size") => {
                let order_fields = match field(map, "value") {
                    Py::Dict(metadata) => field(metadata, "order_fields"),
                    _ => Py::None,
                };
                if let Py::List(order_fields) = order_fields
                    && !order_fields.is_empty()
                {
                    let declared: HashSet<String> =
                        order_fields.iter().map(|item| py_str(&py(item))).collect();
                    let grouped: HashSet<String> = self.group_fields.iter().cloned().collect();
                    if declared == grouped {
                        return ok(Py::Float(self.partition_size as f64));
                    }
                }
                return why("SIZE table-calc addressing does not match visual grouping");
            }
            _ => {}
        }
        if member_of(&kind, &["binary", "conditional", "unary"])? {
            return self.composite_value(map, rows, seen, depth);
        }
        why(format!(
            "agregación no soportada por el oráculo: kind={}",
            repr(&kind)
        ))
    }

    fn composite_value(
        &self,
        expr: Row<'a>,
        rows: &[Row<'a>],
        seen: &[HKey],
        depth: usize,
    ) -> Out<'a> {
        let kind = field(expr, "kind");
        if kind.eq_str("unary") {
            let child = match expr.get("children") {
                None => Py::None,
                Some(children) => py_index(&py(children), 0)?,
            };
            let (operand, reason) = self.value(&child, rows, seen, depth + 1)?;
            if reason.is_some() {
                return Ok((Py::None, reason));
            }
            let op = field(expr, "op");
            if op.eq_str("neg") {
                return ok(py_neg(&operand)?);
            }
            return why(format!("unario no soportado: {}", repr(&op)));
        }
        let children = field_or(expr, "children", EMPTY_LIST);
        if kind.eq_str("conditional") && py_len(&children)? != 3 {
            return why("conditional sin tres hijos");
        }
        let mut evaluated = Vec::new();
        for child in py_iter(&children)? {
            let (value, reason) = self.value(&child, rows, seen, depth + 1)?;
            if reason.is_some() {
                return Ok((Py::None, reason));
            }
            evaluated.push(value);
        }
        if kind.eq_str("binary") {
            let mut values = evaluated.into_iter();
            let left = values.next().ok_or(Exc::Index)?;
            let right = values.next().ok_or(Exc::Index)?;
            return binary_value(&field(expr, "op"), left, right);
        }
        let mut values = evaluated.into_iter();
        let Some(Py::Bool(condition)) = values.next() else {
            return why("condición no booleana");
        };
        let then_value = values.next().ok_or(Exc::Index)?;
        let else_value = values.next().ok_or(Exc::Index)?;
        ok(if condition { then_value } else { else_value })
    }

    fn agg_value(&self, expr: Row<'a>, rows: &[Row<'a>]) -> Out<'a> {
        let name = field(expr, "name");
        let children = field_or(expr, "children", EMPTY_LIST);
        if py_len(&children)? != 1 {
            return why("agg sin un hijo");
        }
        let child = py_index(&children, 0)?;
        let mut raw = Vec::with_capacity(rows.len());
        for row in rows {
            let (value, reason) = self.row_eval.value(&child, row, 0)?;
            if reason.is_some() {
                return Ok((Py::None, reason));
            }
            raw.push(value);
        }
        if name.eq_str("count") {
            return ok(Py::Float(
                raw.iter().filter(|value| !value.is_none()).count() as f64,
            ));
        }
        let non_null: Vec<Py<'a>> = raw.into_iter().filter(|value| !value.is_none()).collect();
        if name.eq_str("count_distinct") {
            return ok(Py::Float(distinct_reprs(&non_null) as f64));
        }
        let numeric: Vec<f64> = non_null
            .iter()
            .filter_map(|value| value.num().map(crate::py::Num::to_f64))
            .collect();
        if numeric.len() != non_null.len() {
            return why("numeric aggregation contains non-numeric values");
        }
        let empty = numeric.is_empty();
        let result = match name.as_str() {
            Some(_)
                if empty
                    && matches!(
                        name.as_str(),
                        Some("sum" | "avg" | "min" | "max" | "median")
                    ) =>
            {
                f64::NAN
            }
            Some("sum") => py_sum(&numeric),
            Some("avg") => py_sum(&numeric) / numeric.len() as f64,
            Some("min") => py_extreme(&numeric, true),
            Some("max") => py_extreme(&numeric, false),
            Some("median") => py_median(&numeric)?,
            _ => return why(format!("agregación no soportada: {}", repr(&name))),
        };
        ok(Py::Float(result))
    }
}

fn predicate_holds(op: &str, actual: &Py, values: &[Py]) -> R<Option<bool>> {
    let first = || values.first().cloned().unwrap_or(Py::None);
    match op {
        "is_null" => Ok(Some(actual.is_none())),
        "is_not_null" => Ok(Some(!actual.is_none())),
        "eq" | "ne" | "neq" => {
            let (left, right) = comparable(actual.clone(), first());
            let equal = py_eq(&left, &right);
            Ok(Some(if op == "eq" { equal } else { !equal }))
        }
        "in" | "not_in" => {
            let hit = values.iter().any(|candidate| {
                let (left, right) = comparable(actual.clone(), candidate.clone());
                py_eq(&left, &right)
            });
            Ok(Some(if op == "in" { hit } else { !hit }))
        }
        "lt" | "lte" | "gt" | "gte" => {
            if actual.is_none() {
                return Ok(Some(false));
            }
            let (left, right) = comparable(actual.clone(), first());
            let numeric = is_num(&left) && is_num(&right);
            let textual = left.as_str().is_some() && right.as_str().is_some();
            if !numeric && !textual {
                return Ok(None);
            }
            let cmp_op = match op {
                "lt" => CmpOp::Lt,
                "lte" => CmpOp::Le,
                "gt" => CmpOp::Gt,
                _ => CmpOp::Ge,
            };
            Ok(Some(py_cmp(&left, &right, cmp_op)?))
        }
        "between" if values.len() == 2 => {
            if actual.is_none() {
                return Ok(Some(false));
            }
            let (low_actual, low) = comparable(actual.clone(), values[0].clone());
            if !py_cmp(&low_actual, &low, CmpOp::Ge)? {
                return Ok(Some(false));
            }
            let (high_actual, high) = comparable(actual.clone(), values[1].clone());
            Ok(Some(py_cmp(&high_actual, &high, CmpOp::Le)?))
        }
        "contains" | "not_contains" | "starts_with" | "ends_with" => {
            if actual.is_none() {
                return Ok(Some(op == "not_contains"));
            }
            let needle = values.first().map(py_str).unwrap_or_default();
            let haystack = py_str(actual);
            Ok(Some(match op {
                "contains" | "not_contains" => {
                    py_lower(&haystack).contains(&py_lower(&needle)) == (op == "contains")
                }
                "starts_with" => haystack.starts_with(&needle),
                _ => haystack.ends_with(&needle),
            }))
        }
        _ => Ok(None),
    }
}

fn apply_filters<'a>(
    rows: &[Row<'a>],
    filters: &Py<'a>,
    row_eval: &RowEval<'a>,
) -> R<Result<Vec<Row<'a>>, String>> {
    let Py::List(items) = filters else {
        return Ok(Err("query.filters no es una lista".to_owned()));
    };
    let mut current: Vec<Row<'a>> = rows.to_vec();
    for item in *items {
        let Value::Object(item) = item else {
            return Ok(Err("filtro no es un objeto".to_owned()));
        };
        let op = field(item, "op");
        if !member_of(&op, &FILTER_OPS)? {
            return Ok(Err(format!("{CAUSA_FILTER_OP}: {}", repr(&op))));
        }
        let op_name = op.as_str().unwrap_or_default();
        let values: Vec<Py<'a>> = match field(item, "values") {
            Py::List(list) => list.iter().map(py).collect(),
            Py::None => Vec::new(),
            other => vec![other],
        };
        let expression = field(item, "expression");
        let mut filtered = Vec::new();
        for row in &current {
            let (actual, reason) = row_eval.value(&expression, row, 0)?;
            if let Some(reason) = reason {
                return Ok(Err(format!("{CAUSA_FILTER}: {reason}")));
            }
            match predicate_holds(op_name, &actual, &values)? {
                None => {
                    return Ok(Err(format!(
                        "{CAUSA_FILTER_OP}: {} con valores {}",
                        repr(&op),
                        repr_list(&values)
                    )));
                }
                Some(true) => filtered.push(*row),
                Some(false) => {}
            }
        }
        current = filtered;
    }
    Ok(Ok(current))
}

fn forecast_period_start<'a>(value: Py<'a>, period: &Py) -> R<Py<'a>> {
    let Py::Str(text) = &value else {
        return Ok(value);
    };
    let monthly = period.eq_str("month");
    if !monthly && !period.eq_str("year") {
        return Ok(value);
    }
    match iso_year_month(text)? {
        None => Ok(value),
        Some((year, month)) => Ok(owned(if monthly {
            format!("{year:04}-{month:02}-01")
        } else {
            format!("{year:04}-01-01")
        })),
    }
}

struct Group<'a> {
    key: Vec<Py<'a>>,
    hkey: Vec<HKey>,
    rows: Vec<Row<'a>>,
}

type Grouping<'a> = (Vec<String>, Vec<Group<'a>>);

fn group_keys<'a>(
    visual: Row<'a>,
    query: Row<'a>,
    rows: &[Row<'a>],
    row_eval: &RowEval<'a>,
) -> R<Result<Grouping<'a>, String>> {
    let Py::List(group_by) = field_or(query, "group_by", EMPTY_LIST) else {
        return Ok(Err("query.group_by no es una lista".to_owned()));
    };
    let (period, time_field) = match field(visual, "forecast") {
        Py::Dict(forecast) => (field(forecast, "period"), field(forecast, "time_field")),
        _ => (Py::None, Py::None),
    };
    let keys: Vec<String> = group_by
        .iter()
        .map(|item| match item {
            Value::Object(item) => py_str(&field(item, "name")),
            _ => "?".to_owned(),
        })
        .collect();
    let mut groups: Vec<Group<'a>> = Vec::new();
    let mut index: HashMap<Vec<HKey>, usize> = HashMap::new();
    for row in rows {
        let mut key_values = Vec::with_capacity(group_by.len());
        for item in group_by {
            let (mut value, reason) = row_eval.value(&py(item), row, 0)?;
            if let Some(reason) = reason {
                return Ok(Err(format!("{CAUSA_GROUP_BY}: {reason}")));
            }
            if period.truthy()
                && let Value::Object(item) = item
                && py_eq(&field(item, "name"), &time_field)
            {
                value = forecast_period_start(value, &period)?;
            }
            key_values.push(normalize_date(value));
        }
        let key = hkeys(&key_values)?;
        match index.get(&key) {
            Some(&position) => groups[position].rows.push(row),
            None => {
                index.insert(key.clone(), groups.len());
                groups.push(Group {
                    key: key_values,
                    hkey: key,
                    rows: vec![*row],
                });
            }
        }
    }
    let mut keyed: Vec<(String, Group<'a>)> = groups
        .into_iter()
        .map(|group| (repr_tuple(&group.key), group))
        .collect();
    keyed.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(Ok((
        keys,
        keyed.into_iter().map(|(_, group)| group).collect(),
    )))
}

fn forecast_limitation(visual: Row) -> R<Result<(usize, Vec<String>), String>> {
    let Py::Dict(forecast) = field(visual, "forecast") else {
        return Ok(Ok((0, Vec::new())));
    };
    let period = field(forecast, "period");
    let time_field = field(forecast, "time_field");
    if !member_of(&period, &["month", "year"])? || time_field.as_str().is_none() {
        return Ok(Err(format!(
            "{CAUSA_FORECAST}: periodo o campo temporal no soportado"
        )));
    }
    let ignore_last = match field_or(forecast, "ignore_last", Py::Int(0)) {
        Py::Int(value) => usize::try_from(value.max(0)).unwrap_or(usize::MAX),
        _ => 0,
    };
    Ok(Ok((ignore_last, vec!["forecast_not_evaluated".to_owned()])))
}

struct Selection<'a> {
    measures: Vec<(String, Py<'a>)>,
    unsupported: Vec<String>,
    has_candidates: bool,
}

fn select_measures<'a>(
    query: Row<'a>,
    metrics: &HashMap<String, &'a Value>,
    group_eval: &GroupEval<'a, '_>,
    sample_rows: &[Row<'a>],
) -> R<Result<Selection<'a>, String>> {
    let Py::List(select) = field_or(query, "select", EMPTY_LIST) else {
        return Ok(Err("query.select no es una lista".to_owned()));
    };
    let mut selection = Selection {
        measures: Vec::new(),
        unsupported: Vec::new(),
        has_candidates: false,
    };
    let mut candidates = 0;
    for item in select {
        let Value::Object(item) = item else {
            continue;
        };
        let Py::Dict(expression) = field(item, "expression") else {
            continue;
        };
        let kind = field(expression, "kind");
        if !member_of(&kind, &SELECT_KINDS)? {
            continue;
        }
        candidates += 1;
        let alias = match field(item, "alias") {
            Py::Str(text) if !text.is_empty() => text.to_string(),
            _ => or_empty_str(&field(expression, "name")),
        };
        let mut resolved = Py::Dict(expression);
        if kind.eq_str("measure_ref") {
            let name = field(expression, "name");
            let metric = str_key(&name)?.and_then(|key| metrics.get(key));
            let Some(Value::Object(metric)) = metric else {
                selection
                    .unsupported
                    .push(format!("{alias}: medida no declarada"));
                continue;
            };
            resolved = field(metric, "expression");
        }
        let (value, reason) = group_eval.value(&resolved, sample_rows, &[], 0)?;
        if let Some(reason) = reason
            && value.is_none()
        {
            selection.unsupported.push(format!("{alias}: {reason}"));
            continue;
        }
        selection.measures.push((alias, resolved));
    }
    if candidates == 0 {
        return Ok(Err(CAUSA_NO_MEASURE.to_owned()));
    }
    selection.has_candidates = true;
    Ok(Ok(selection))
}

fn row_level_measures<'a>(metrics: &[(String, &'a Value)]) -> R<HashMap<String, &'a Value>> {
    let mut row_measures = HashMap::new();
    for (name, metric) in metrics {
        let Value::Object(metric) = metric else {
            continue;
        };
        let Some(expression @ Value::Object(body)) = metric.get("expression") else {
            continue;
        };
        let kind = field(body, "kind");
        if kind.eq_str("agg") {
            let children = field_or(body, "children", EMPTY_LIST);
            if py_len(&children)? == 1
                && let Py::Dict(_) = py_index(&children, 0)?
                && let Some(Value::Array(items)) = body.get("children")
            {
                row_measures.insert(name.clone(), &items[0]);
            }
        } else if kind.eq_str("literal") {
            row_measures.insert(name.clone(), expression);
        }
    }
    Ok(row_measures)
}

fn same_number(actual: &Py, expected: &Py) -> R<bool> {
    let Some(expected) = expected.any_num() else {
        return Err(Exc::Type);
    };
    let expected = expected.to_f64();
    if expected.is_nan() {
        return Ok(actual.is_none() || actual.is_nan());
    }
    let Some(actual) = actual.num() else {
        return Ok(false);
    };
    let actual = actual.to_f64();
    if actual == expected {
        return Ok(true);
    }
    if actual.is_infinite() || expected.is_infinite() {
        return Ok(false);
    }
    let diff = (expected - actual).abs();
    Ok(diff <= (TOLERANCE_RELATIVE * expected).abs()
        || diff <= (TOLERANCE_RELATIVE * actual).abs()
        || diff <= TOLERANCE_ABSOLUTE)
}

fn matches_value(actual: &Py, expected: &Py) -> R<bool> {
    if expected.is_none() || expected.is_nan() {
        return Ok(actual.is_none() || actual.is_nan());
    }
    if matches!(expected, Py::Bool(_)) || matches!(actual, Py::Bool(_)) {
        return Ok(matches!((actual, expected), (Py::Bool(a), Py::Bool(b)) if a == b));
    }
    if expected.as_str().is_some() {
        return Ok(py_eq(actual, expected));
    }
    same_number(actual, expected)
}

struct Model<'a> {
    metrics: Vec<(String, &'a Value)>,
    calc_fields: HashMap<String, &'a Value>,
    parameters: HashMap<String, Py<'a>>,
}

fn semantic_model<'a>(context: &Py<'a>) -> R<Model<'a>> {
    let semantic = || get_attr_or(context, "semantic_model", Py::Dict(empty_map()));
    let mut metrics: Vec<(String, &'a Value)> = Vec::new();
    let mut metric_index: HashMap<String, usize> = HashMap::new();
    if let Py::List(items) = get_attr_or(&semantic()?, "metrics", EMPTY_LIST)? {
        for metric in items {
            if let Value::Object(map) = metric
                && let Some(Value::String(name)) = map.get("name")
            {
                match metric_index.get(name) {
                    Some(&position) => metrics[position].1 = metric,
                    None => {
                        metric_index.insert(name.clone(), metrics.len());
                        metrics.push((name.clone(), metric));
                    }
                }
            }
        }
    } else {
        py_iter(&get_attr_or(&semantic()?, "metrics", EMPTY_LIST)?)?;
    }
    let mut calc_fields = HashMap::new();
    for entity in py_iter(&get_attr_or(&semantic()?, "entities", EMPTY_LIST)?)? {
        let Py::Dict(entity) = entity else {
            continue;
        };
        for entity_field in py_iter(&field_or(entity, "fields", EMPTY_LIST))? {
            if let Py::Dict(entity_field) = entity_field
                && let Some(expression @ Value::Object(_)) = entity_field.get("expression")
            {
                calc_fields.insert(py_str(&field(entity_field, "name")), expression);
            }
        }
    }
    let mut parameters = HashMap::new();
    for parameter in py_iter(&get_attr_or(&semantic()?, "parameters", EMPTY_LIST)?)? {
        if let Py::Dict(parameter) = parameter
            && let Some(Value::String(name)) = parameter.get("name")
        {
            parameters.insert(name.clone(), field(parameter, "default_value"));
        }
    }
    Ok(Model {
        metrics,
        calc_fields,
        parameters,
    })
}

fn empty_map() -> &'static Map<String, Value> {
    static EMPTY: std::sync::OnceLock<Map<String, Value>> = std::sync::OnceLock::new();
    EMPTY.get_or_init(Map::new)
}

pub fn evaluate_visual<'a>(
    visual: &Py<'a>,
    runtime_result: &Py<'a>,
    context: &Py<'a>,
) -> R<Verdict> {
    let Py::Dict(visual) = visual else {
        return Err(Exc::Attribute);
    };
    let head = (
        py_str(&field_or(visual, "name", owned(String::new()))),
        py_str(&field_or(visual, "page", owned(String::new()))),
        py_str(&field_or(visual, "kind", owned(String::new()))),
    );
    let Py::Dict(query) = field(visual, "query") else {
        return Ok(Verdict::blocked(&head, CAUSA_NO_MEASURE));
    };
    let datasets = get_attr_or(context, "datasets", Py::Dict(empty_map()))?;
    let source = field(query, "from_datasource");
    let Py::Dict(datasets) = datasets else {
        return Err(Exc::Attribute);
    };
    let dataset = str_key(&source)?.and_then(|key| datasets.get(key));
    let rows: Option<Vec<Row<'a>>> = match dataset {
        Some(Value::Object(dataset)) => match dataset.get("rows") {
            Some(Value::Array(items)) => items
                .iter()
                .map(|item| match item {
                    Value::Object(row) => Some(row),
                    _ => None,
                })
                .collect(),
            _ => None,
        },
        _ => None,
    };
    let Some(rows) = rows else {
        return Ok(Verdict::blocked(&head, CAUSA_DATASET));
    };
    if rows.is_empty() {
        return Ok(Verdict::blocked(&head, CAUSA_NO_VALUES));
    }
    if !field(query, "limit").is_none() {
        return Ok(Verdict::blocked(&head, CAUSA_LIMITED));
    }
    let model = semantic_model(context)?;
    let metrics_by_name: HashMap<String, &'a Value> = model.metrics.iter().cloned().collect();
    let row_eval = RowEval {
        row_measures: row_level_measures(&model.metrics)?,
        calc_fields: model.calc_fields,
        parameters: model.parameters,
        rows: rows.clone(),
        lod_cache: RefCell::new(HashMap::new()),
        lod_partitions: RefCell::new(HashMap::new()),
        regex_cache: RefCell::new(HashMap::new()),
    };
    let filtered = match apply_filters(&rows, &field_or(query, "filters", EMPTY_LIST), &row_eval)? {
        Ok(filtered) => filtered,
        Err(blocker) => return Ok(Verdict::blocked(&head, blocker)),
    };
    let (group_names, mut grouped) = match group_keys(visual, query, &filtered, &row_eval)? {
        Ok(result) => result,
        Err(blocker) => return Ok(Verdict::blocked(&head, blocker)),
    };
    let (ignore_last, mut limitations) = match forecast_limitation(visual)? {
        Ok(result) => result,
        Err(blocker) => return Ok(Verdict::blocked(&head, blocker)),
    };
    if ignore_last > 0 {
        if ignore_last < grouped.len() {
            grouped.truncate(grouped.len() - ignore_last);
        } else {
            grouped.clear();
        }
    }
    let group_eval = GroupEval {
        metrics: &metrics_by_name,
        row_eval: &row_eval,
        group_fields: group_names.clone(),
        partition_size: grouped.len(),
    };
    let sample_rows = if filtered.is_empty() {
        &rows
    } else {
        &filtered
    };
    let selection = match select_measures(query, &metrics_by_name, &group_eval, sample_rows)? {
        Ok(selection) => selection,
        Err(blocker) => return Ok(Verdict::blocked(&head, blocker)),
    };
    limitations.extend(
        selection
            .unsupported
            .iter()
            .map(|item| format!("unsupported_measure: {item}")),
    );
    if selection.measures.is_empty() {
        if !selection.has_candidates {
            return Ok(Verdict::blocked(&head, CAUSA_NO_MEASURE));
        }
        let mut verdict = Verdict::blocked(&head, CAUSA_TABLE_CALC);
        verdict.limitations = limitations;
        verdict.detail = selection
            .unsupported
            .first()
            .cloned()
            .unwrap_or_else(|| "sin medidas seleccionadas".to_owned());
        return Ok(verdict);
    }
    if runtime_result.is_none() {
        let mut verdict = Verdict::blocked(&head, CAUSA_RUNTIME_RESULT);
        verdict.limitations = limitations;
        return Ok(verdict);
    }
    let expected = Expected {
        group_names: &group_names,
        grouped: &grouped,
        measures: &selection.measures,
        group_eval: &group_eval,
    };
    compare_runtime(&head, visual, runtime_result, &expected, limitations)
}

struct Expected<'a, 'g, 'e> {
    group_names: &'g [String],
    grouped: &'g [Group<'a>],
    measures: &'g [(String, Py<'a>)],
    group_eval: &'g GroupEval<'a, 'e>,
}

fn compare_runtime<'a>(
    head: &(String, String, String),
    visual: Row<'a>,
    runtime_result: &Py<'a>,
    expected: &Expected<'a, '_, '_>,
    limitations: Vec<String>,
) -> R<Verdict> {
    let Expected {
        group_names,
        grouped,
        measures,
        group_eval,
    } = *expected;
    let mut verdict = Verdict::new(head, "mismatch", None);
    verdict.limitations = limitations;
    let mut expected_keys: HashSet<String> = group_names
        .iter()
        .map(|key| format!("field:{key}"))
        .collect();
    expected_keys.extend(measures.iter().map(|(alias, _)| format!("measure:{alias}")));
    let mut actual_columns: HashMap<String, Vec<Py<'a>>> = HashMap::new();
    if runtime_result.truthy() {
        let Py::Dict(runtime) = runtime_result else {
            return Err(Exc::Attribute);
        };
        for (key, value) in runtime.iter() {
            if expected_keys.contains(key) {
                let column = match py(value) {
                    Py::List(items) => items.iter().map(py).collect(),
                    other => vec![other],
                };
                actual_columns.insert(key.clone(), column);
            }
        }
    }
    let mut missing: Vec<&String> = expected_keys
        .iter()
        .filter(|key| !actual_columns.contains_key(*key))
        .collect();
    if !missing.is_empty() {
        missing.sort();
        let names: Vec<Py> = missing.iter().map(|key| owned(key.to_string())).collect();
        verdict.differences = vec![format!("missing result columns: {}", repr_list(&names))];
        return Ok(verdict);
    }
    let lengths: HashSet<usize> = actual_columns.values().map(Vec::len).collect();
    if lengths.len() != 1 {
        verdict.differences = vec!["ragged result".to_owned()];
        return Ok(verdict);
    }
    let row_count = lengths.into_iter().next().unwrap_or(0);
    let mut actual_order: Vec<(Vec<HKey>, Vec<Py<'a>>)> = Vec::new();
    let mut actual_by_group = HashMap::<Vec<HKey>, usize>::new();
    let measure_columns: Vec<_> = measures
        .iter()
        .map(|(alias, _)| (alias, &actual_columns[&format!("measure:{alias}")]))
        .collect();
    let mut differences = Vec::new();
    let mut row_keys: Vec<Vec<Py<'a>>> = vec![Vec::with_capacity(group_names.len()); row_count];
    for name in group_names {
        let column = &actual_columns[&format!("field:{name}")];
        for (key, value) in row_keys.iter_mut().zip(column.iter()) {
            key.push(normalize_date(value.clone()));
        }
    }
    for (index, key) in row_keys.into_iter().enumerate() {
        let hashed = hkeys(&key)?;
        if let Some(&first) = actual_by_group.get(&hashed) {
            for (alias, column) in &measure_columns {
                if differences.len() >= MAX_DIFFERENCES {
                    break;
                }
                let (previous, duplicate) = (&column[first], &column[index]);
                let same = if matches!(previous, Py::Bool(_)) || matches!(duplicate, Py::Bool(_)) {
                    matches!((previous, duplicate), (Py::Bool(a), Py::Bool(b)) if a == b)
                } else if is_num(previous) && is_num(duplicate)
                    || previous.is_none()
                    || previous.is_nan()
                {
                    matches_value(duplicate, previous)?
                } else {
                    py_eq(previous, duplicate)
                };
                if !same {
                    differences.push(format!(
                        "conflicting duplicate group {} for measure:{alias}: first={} duplicate={}",
                        repr_tuple(&key),
                        repr(previous),
                        repr(duplicate),
                    ));
                }
            }
        } else {
            actual_by_group.insert(hashed.clone(), index);
            actual_order.push((hashed, key));
        }
    }
    let expected_set: HashSet<&Vec<HKey>> = grouped.iter().map(|group| &group.hkey).collect();
    let mut extra: Vec<&Vec<Py<'a>>> = actual_order
        .iter()
        .filter(|(hashed, _)| !expected_set.contains(hashed))
        .map(|(_, key)| key)
        .collect();
    if verdict
        .limitations
        .iter()
        .any(|item| item == "forecast_not_evaluated")
        && !grouped.is_empty()
    {
        let time_field = match field(visual, "forecast") {
            Py::Dict(forecast) => field(forecast, "time_field"),
            _ => Py::None,
        };
        if let Some(time_field) = time_field.as_str()
            && let Some(time_index) = group_names.iter().position(|name| name == time_field)
        {
            let expected_times: Vec<&Py<'a>> = grouped
                .iter()
                .map(|group| &group.key[time_index])
                .filter(|value| !value.is_none())
                .collect();
            if !expected_times.is_empty() {
                match prune_future(&extra, &expected_times, time_index) {
                    Ok(kept) => extra = kept,
                    Err(Exc::Type) => {}
                    Err(other) => return Err(other),
                }
            }
        }
    }
    let mut extra_reprs: Vec<String> = extra.iter().map(|key| repr_tuple(key)).collect();
    extra_reprs.sort();
    differences.extend(
        extra_reprs
            .into_iter()
            .map(|key| format!("extra group: {key}")),
    );
    let mut checked = 0;
    for group in grouped {
        let key_repr = repr_tuple(&group.key);
        let Some(&index) = actual_by_group.get(&group.hkey) else {
            differences.push(format!("missing group: {key_repr}"));
            continue;
        };
        for (alias, expression) in measures {
            let (expected, reason) = group_eval.value(expression, &group.rows, &[], 0)?;
            if let Some(reason) = reason {
                differences.push(format!(
                    "measure:{alias} {key_repr}: no evaluable ({reason})"
                ));
                continue;
            }
            let column = &actual_columns[&format!("measure:{alias}")];
            let Some(actual) = column.get(index) else {
                differences.push(format!("missing measure:{alias} for {key_repr}"));
                continue;
            };
            checked += 1;
            if !matches_value(actual, &expected)? {
                differences.push(format!(
                    "measure:{alias} {key_repr}: actual={} expected={}",
                    repr(actual),
                    repr(&expected)
                ));
            }
        }
    }
    verdict.checked_values = checked;
    verdict.groups = grouped.len();
    if !differences.is_empty() {
        differences.truncate(MAX_DIFFERENCES);
        verdict.differences = differences;
        return Ok(verdict);
    }
    if checked == 0 {
        if grouped.is_empty() && row_count == 0 {
            verdict.status = "match";
            verdict.limitations.push("empty_result_verified".to_owned());
            return Ok(verdict);
        }
        verdict.status = "not_evaluable";
        verdict.cause = Some(CAUSA_NO_VALUES.to_owned());
        return Ok(verdict);
    }
    verdict.status = "match";
    Ok(verdict)
}

fn prune_future<'k, 'a>(
    extra: &[&'k Vec<Py<'a>>],
    expected_times: &[&Py<'a>],
    time_index: usize,
) -> R<Vec<&'k Vec<Py<'a>>>> {
    let mut boundary = expected_times[0];
    for item in &expected_times[1..] {
        if py_cmp(item, boundary, CmpOp::Gt)? {
            boundary = item;
        }
    }
    let mut kept = Vec::new();
    for key in extra {
        let value = &key[time_index];
        if value.is_none() || py_cmp(value, boundary, CmpOp::Le)? {
            kept.push(*key);
        }
    }
    Ok(kept)
}
