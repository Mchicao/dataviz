use super::{aggregates, resolve};
use crate::{
    context::steady,
    errors::*,
    model::*,
    sql::{Bindings, Sql, ident, output, sorted_column},
};
use dataviz_dataset_snapshot::{PhysicalField, PhysicalType as T};
use dataviz_service_core::ServiceResult;
use serde_json::{Value, json};
use std::collections::BTreeMap;

const MAX_OPENED: usize = 32;
const COLUMN: &str = "__along_";
const ROWS: &str = "__along_rows";
const WHOLE: &str = "ROWS BETWEEN UNBOUNDED PRECEDING AND UNBOUNDED FOLLOWING";
const INCOMPLETE: &str =
    "error('This table calculation needs a value in every cell that it crosses')";

#[derive(Clone)]
pub(crate) struct Along {
    names: Vec<String>,
    select: Vec<Expression>,
    having: Vec<Predicate>,
    sorts: Vec<(usize, bool)>,
    orders: Vec<Vec<(usize, bool)>>,
}

struct Scope {
    along: Vec<usize>,
    every: Vec<usize>,
    dimensions: Vec<Expression>,
}

fn column(index: usize) -> String {
    format!("{COLUMN}{index}")
}
fn metric<'a>(model: &'a SemanticModel, name: &str) -> ServiceResult<&'a Metric> {
    model
        .metrics
        .iter()
        .find(|metric| metric.name == name)
        .ok_or_else(unsupported)
}
fn is_along(e: &Expression) -> bool {
    e.kind == "window" && e.op.starts_with("along:")
}
fn reads_along(e: &Expression, model: &SemanticModel, depth: usize) -> bool {
    is_along(e)
        || (e.kind == "measure_ref"
            && depth < MAX_OPENED
            && metric(model, &e.name)
                .is_ok_and(|metric| reads_along(&metric.expression, model, depth + 1)))
        || e.children
            .iter()
            .any(|child| reads_along(child, model, depth))
}
fn reads_functions(e: &Expression) -> bool {
    (e.kind == "window" && !e.op.is_empty()) || e.children.iter().any(reads_functions)
}
fn alike(a: &Expression, b: &Expression) -> bool {
    a.kind == b.kind
        && a.name == b.name
        && a.entity == b.entity
        && a.op == b.op
        && a.value == b.value
        && a.children.len() == b.children.len()
        && a.children.iter().zip(&b.children).all(|(a, b)| alike(a, b))
}
fn is_aggregated(e: &Expression) -> Option<bool> {
    match e.kind.as_str() {
        "agg" | "lod" | "modify" | "window" | "measure_ref" => Some(true),
        "field_ref" | "lookup_map" | "set_membership" => Some(false),
        _ => e
            .children
            .iter()
            .filter_map(is_aggregated)
            .reduce(|left, right| left && right),
    }
}
fn opened(
    e: &Expression,
    base: &str,
    model: &SemanticModel,
    depth: usize,
) -> ServiceResult<Expression> {
    if !reads_along(e, model, depth) {
        return Ok(e.clone());
    }
    if e.kind == "measure_ref" {
        let metric = metric(model, &e.name)?;
        if !metric.entity.is_empty() && metric.entity != base {
            return Err(unsupported());
        }
        return opened(&metric.expression, base, model, depth + 1);
    }
    let mut out = e.clone();
    out.children = e
        .children
        .iter()
        .map(|child| opened(child, base, model, depth))
        .collect::<ServiceResult<_>>()?;
    Ok(out)
}

struct Splitter<'a> {
    model: &'a SemanticModel,
    base: &'a str,
    parameters: &'a BTreeMap<String, Value>,
    budget: usize,
    keys: Vec<Expression>,
    inner: Vec<SelectItem>,
}
impl Splitter<'_> {
    fn resolved(&mut self, e: &Expression) -> ServiceResult<Expression> {
        resolve(
            e,
            self.base,
            self.model,
            self.parameters,
            &mut self.budget,
            (1, false),
        )
    }
    fn key(&mut self, e: &Expression) -> ServiceResult<Option<usize>> {
        if self.keys.is_empty() || aggregates(e) {
            return Ok(None);
        }
        let e = self.resolved(e)?;
        Ok(self.keys.iter().position(|key| alike(key, &e)))
    }
    fn place(&mut self, e: &Expression) -> usize {
        if let Some(index) = self.inner.iter().position(|item| item.expression == *e) {
            return index;
        }
        self.inner.push(SelectItem {
            expression: e.clone(),
            alias: column(self.inner.len()),
        });
        self.inner.len() - 1
    }
    fn read(&mut self, e: &Expression) -> Expression {
        Expression::field(&column(self.place(e)))
    }
    fn total(&mut self, e: &Expression, scope: &Scope) -> ServiceResult<Expression> {
        let [value] = e.children.as_slice() else {
            return Err(unsupported());
        };
        let model = self.model;
        let mut body = value;
        for _ in 0..MAX_OPENED {
            if body.kind == "measure_ref" {
                body = &metric(model, &body.name)?.expression;
            }
        }
        let is_added = body.kind == "agg" && !body.distinct && body.children.len() == 1;
        let function = match body.name.as_str() {
            "sum" | "count" if is_added => "sum:*:*",
            "min" if is_added => "min:*:*",
            "max" if is_added => "max:*:*",
            _ => {
                let mut whole = Expression {
                    kind: "lod".into(),
                    name: "exclude".into(),
                    children: vec![value.clone()],
                    ..Default::default()
                };
                whole.children.extend(scope.dimensions.iter().cloned());
                return Ok(self.read(&whole));
            }
        };
        let value = self.read(value);
        Ok(scoped(function, vec![value], scope))
    }
    fn layered(&mut self, e: &Expression, scope: Option<&Scope>) -> ServiceResult<Expression> {
        if is_along(e) {
            let count = e.op["along:".len()..]
                .parse::<usize>()
                .map_err(|_| unsupported())?;
            let [body, dimensions @ ..] = e.children.as_slice() else {
                return Err(unsupported());
            };
            if scope.is_some() || !(1..=dimensions.len()).contains(&count) {
                return Err(unsupported());
            }
            let mut along = Vec::new();
            for dimension in dimensions {
                along.push(self.key(dimension)?.ok_or_else(unsupported)?);
            }
            let every = along.split_off(count);
            let scope = Scope {
                along,
                every,
                dimensions: dimensions[..count].to_vec(),
            };
            return self.layered(body, Some(&scope));
        }
        if let Some(scope) = scope
            && e.kind == "window"
            && !e.op.is_empty()
        {
            if e.op == "total" {
                return self.total(e, scope);
            }
            let children = e
                .children
                .iter()
                .map(|child| self.layered(child, Some(scope)))
                .collect::<ServiceResult<Vec<_>>>()?;
            return Ok(scoped(&e.op, children, scope));
        }
        if !reads_functions(e) {
            if matches!(e.kind.as_str(), "literal" | "parameter_ref") {
                return Ok(e.clone());
            }
            if let Some(key) = self.key(e)? {
                return Ok(Expression::field(&column(key)));
            }
            if is_aggregated(e) == Some(true) {
                return Ok(self.read(e));
            }
        }
        if e.children.is_empty() || matches!(e.kind.as_str(), "agg" | "lod" | "modify" | "window") {
            return Err(unsupported());
        }
        let mut out = e.clone();
        out.children = e
            .children
            .iter()
            .map(|child| self.layered(child, scope))
            .collect::<ServiceResult<_>>()?;
        Ok(out)
    }
    fn sorted_key(&mut self, e: &Expression) -> ServiceResult<Option<usize>> {
        let is_listed = e.kind == "agg"
            && e.name == "min"
            && e.children
                .first()
                .is_some_and(|rank| rank.kind == "conditional");
        let is_total = e.kind == "lod" && e.name == "exclude";
        if !is_listed && !is_total {
            return Ok(None);
        }
        let e = self.resolved(e)?;
        let fields = e.fields();
        let mut found = self.keys.iter().enumerate().filter(|(_, key)| {
            if is_total {
                !e.children[1..].iter().any(|other| alike(key, other))
            } else {
                key.kind == "field_ref" && fields.contains(&key.name)
            }
        });
        let first = found.next().map(|(index, _)| index);
        Ok(first.filter(|_| found.next().is_none()))
    }
}
fn scoped(op: &str, children: Vec<Expression>, scope: &Scope) -> Expression {
    Expression {
        kind: "window".into(),
        op: op.into(),
        value: json!({"along":scope.along,"every":scope.every}),
        children,
        ..Default::default()
    }
}

pub(super) fn split(
    model: &SemanticModel,
    q: &QuerySpec,
) -> ServiceResult<Option<(QuerySpec, Along)>> {
    let is_read = q
        .select
        .iter()
        .map(|item| &item.expression)
        .chain(q.filters.iter().map(|p| &p.expression))
        .chain(q.selections.iter().map(|p| &p.expression))
        .any(|e| reads_along(e, model, 0));
    if !is_read {
        return Ok(None);
    }
    if !q.facts.is_empty() || q.omit_blank_rows || q.blanks_as_zero {
        return Err(unsupported());
    }
    let mut q = q.clone();
    q.sort_by_outputs();
    q.check_sort_names(model)?;
    let names = output(&q)?;
    let base = q.from_datasource.clone();
    let parameters = q.parameters.clone();
    let mut splitter = Splitter {
        model,
        base: &base,
        parameters: &parameters,
        budget: super::MAX_NODES,
        keys: Vec::new(),
        inner: Vec::new(),
    };
    for (index, key) in q.group_by.iter().enumerate() {
        let resolved = splitter.resolved(key)?;
        splitter.keys.push(resolved);
        splitter.inner.push(SelectItem {
            expression: key.clone(),
            alias: column(index),
        });
    }
    let mut select = Vec::new();
    for item in &q.select {
        let e = opened(&item.expression, &base, model, 0)?;
        select.push(if reads_functions(&e) {
            splitter.layered(&e, None)?
        } else if let Some(key) = splitter.key(&e)? {
            Expression::field(&column(key))
        } else {
            splitter.read(&e)
        });
    }
    let mut having = Vec::new();
    for list in [&mut q.filters, &mut q.selections] {
        let (late, early): (Vec<_>, Vec<_>) = std::mem::take(list)
            .into_iter()
            .partition(|p| reads_along(&p.expression, model, 0));
        *list = early;
        for mut p in late {
            let e = opened(&p.expression, &base, model, 0)?;
            p.expression = splitter.layered(&e, None)?;
            having.push(p);
        }
    }
    let mut sorts = Vec::new();
    let mut orders: Vec<Vec<(usize, bool)>> = vec![Vec::new(); q.group_by.len()];
    let mut pending = Vec::new();
    for sort in &q.sort_by {
        let index = sorted_column(sort, &names)?;
        let is_desc = sort.direction == "desc";
        sorts.push((index, is_desc));
        let place = select[index]
            .name
            .strip_prefix(COLUMN)
            .and_then(|place| place.parse::<usize>().ok());
        let Some(place) = place else {
            continue;
        };
        if let Some(order) = orders.get_mut(place) {
            order.append(&mut pending);
            order.push((place, is_desc));
        } else if let Some(key) = splitter.sorted_key(&q.select[index].expression)? {
            orders[key].push((place, is_desc));
        } else {
            pending.push((place, is_desc));
        }
    }
    if let [order] = orders.as_mut_slice() {
        order.append(&mut pending);
    }
    for (key, order) in orders.iter_mut().enumerate() {
        if order.iter().all(|(place, _)| *place != key) {
            order.push((key, false));
        }
    }
    let inner = splitter.inner;
    q.select = inner;
    q.sort_by = Vec::new();
    Ok(Some((
        q,
        Along {
            names,
            select,
            having,
            sorts,
            orders,
        },
    )))
}

struct Layers<'a> {
    query: &'a QuerySpec,
    params: &'a mut Bindings,
    orders: &'a [Vec<(usize, bool)>],
    fields: BTreeMap<String, PhysicalField>,
    levels: BTreeMap<String, usize>,
    layers: Vec<Vec<String>>,
    made: BTreeMap<(usize, String), String>,
}
impl Layers<'_> {
    fn sql(&mut self) -> Sql<'_> {
        Sql {
            fields: &self.fields,
            params: &mut *self.params,
            query: self.query,
        }
    }
    fn declare(&mut self, name: &str, kind: Option<T>) {
        if let Some(physical_type) = kind {
            self.fields.insert(
                name.to_owned(),
                PhysicalField {
                    name: name.to_owned(),
                    nullable: true,
                    physical_type,
                    precision: None,
                    scale: None,
                    time_unit: None,
                    timezone: None,
                },
            );
        }
    }
    fn add(&mut self, sql: String, level: usize, kind: Option<T>) -> Expression {
        let key = (level, sql);
        if let Some(name) = self.made.get(&key) {
            return Expression::field(name);
        }
        let name = format!("{COLUMN}w{}", self.made.len());
        if self.layers.len() == level {
            self.layers.push(Vec::new());
        }
        self.layers[level].push(format!("{} AS {name}", key.1));
        self.levels.insert(name.clone(), level + 1);
        self.declare(&name, kind);
        self.made.insert(key, name.clone());
        Expression::field(&name)
    }
    fn read(&mut self, e: &Expression) -> ServiceResult<(String, Option<T>, usize)> {
        let level = e
            .fields()
            .iter()
            .filter_map(|name| self.levels.get(name).copied())
            .max()
            .unwrap_or(0);
        let kind = self.sql().kind(e);
        Ok((self.sql().expr(e)?, kind, level))
    }
    fn partition(&self, left_out: &[&[usize]]) -> String {
        let keys: Vec<_> = (0..self.orders.len())
            .filter(|key| left_out.iter().all(|keys| !keys.contains(key)))
            .map(column)
            .collect();
        if keys.is_empty() {
            String::new()
        } else {
            format!("PARTITION BY {} ", keys.join(","))
        }
    }
    fn order(&self, along: &[usize], reversed: bool) -> String {
        along
            .iter()
            .flat_map(|key| &self.orders[*key])
            .map(|(place, is_desc)| {
                let direction = if *is_desc != reversed {
                    "DESC NULLS LAST"
                } else {
                    "ASC NULLS FIRST"
                };
                format!("{} {direction}", column(*place))
            })
            .collect::<Vec<_>>()
            .join(",")
    }
    fn lower(&mut self, e: &Expression) -> ServiceResult<Expression> {
        if e.kind == "window" {
            return self.function(e);
        }
        let mut out = e.clone();
        out.children = e
            .children
            .iter()
            .map(|child| self.lower(child))
            .collect::<ServiceResult<_>>()?;
        Ok(out)
    }
    fn function(&mut self, e: &Expression) -> ServiceResult<Expression> {
        let keys = |name: &str| -> Vec<usize> {
            e.value[name]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|key| key.as_u64().map(|key| key as usize))
                .collect()
        };
        let (along, every) = (keys("along"), keys("every"));
        let value = match e.children.as_slice() {
            [] => None,
            [value] => Some(self.lower(value)?),
            _ => return Err(unsupported()),
        };
        let (x, kind, level) = match &value {
            Some(value) => self.read(value)?,
            None => (String::new(), None, 0),
        };
        let mark = self.partition(&[&along]);
        let sorted = self.order(&along, false);
        let ordered = format!("{mark}ORDER BY {sorted}");
        let row = format!("row_number() OVER ({ordered})");
        let size = format!("count(*) OVER ({mark})");
        let parts: Vec<&str> = e.op.split(':').collect();
        let (mut before, mut after) = (false, false);
        let (sql, kind) = match (parts.as_slice(), &value) {
            (["index"], None) => {
                before = true;
                (row, Some(T::Int64))
            }
            (["first"], None) => {
                before = true;
                (format!("(1-{row})"), Some(T::Int64))
            }
            (["last"], None) => {
                after = true;
                (format!("({size}-{row})"), Some(T::Int64))
            }
            (["size"], None) => {
                (before, after) = (true, true);
                (size, Some(T::Int64))
            }
            (["lookup", "first"], Some(_)) => {
                before = true;
                (format!("first_value({x}) OVER ({ordered} {WHOLE})"), kind)
            }
            (["lookup", "last"], Some(_)) => {
                after = true;
                (format!("last_value({x}) OVER ({ordered} {WHOLE})"), kind)
            }
            (["lookup", offset], Some(value)) => {
                let offset = offset.parse::<i64>().map_err(|_| unsupported())?;
                let function = match offset {
                    0 => return Ok(value.clone()),
                    ..0 => "lag",
                    _ => "lead",
                };
                (before, after) = (offset < 0, offset > 0);
                let distance = offset.unsigned_abs();
                (format!("{function}({x},{distance}) OVER ({ordered})"), kind)
            }
            (["rank", method, direction @ ("asc" | "desc")], Some(_)) => {
                let ranked = if kind == Some(T::Float64) {
                    steady(&x)
                } else {
                    x.clone()
                };
                let by = format!("{mark}ORDER BY {ranked} {direction} NULLS LAST");
                let whole = format!("count({ranked}) OVER ({mark})");
                let (place, kind) = match *method {
                    "competition" => (format!("rank() OVER ({by})"), T::Int64),
                    "dense" => (format!("dense_rank() OVER ({by})"), T::Int64),
                    "modified" => (format!("count({ranked}) OVER ({by})"), T::Int64),
                    "unique" => (format!("row_number() OVER ({by},{sorted})"), T::Int64),
                    "percentile" => (
                        format!(
                            "CASE WHEN {whole}=1 THEN error('A single value has no percentile rank') ELSE (count({ranked}) OVER ({by})-1)/({whole}-1) END"
                        ),
                        T::Float64,
                    ),
                    _ => return Err(unsupported()),
                };
                (
                    format!("CASE WHEN {x} IS NOT NULL THEN {place} END"),
                    Some(kind),
                )
            }
            ([aggregate, from, to], Some(_)) => {
                let is_float = kind == Some(T::Float64);
                let (function, kind) = match *aggregate {
                    "sum" if is_float => ("fsum", kind),
                    "avg" if is_float => ("favg", kind),
                    "sum" | "min" | "max" => (*aggregate, kind),
                    "avg" | "median" | "product" => (*aggregate, Some(T::Float64)),
                    "count" => (*aggregate, Some(T::Int64)),
                    _ => return Err(unsupported()),
                };
                let mut bound = |text: &str, unbounded: &str| -> ServiceResult<(String, i64)> {
                    if text == "*" {
                        return Ok((format!("UNBOUNDED {unbounded}"), 0));
                    }
                    let place = text.parse::<i64>().map_err(|_| unsupported())?;
                    before |= place < 0;
                    after |= place > 0;
                    let side = match place {
                        0 => "CURRENT ROW".to_owned(),
                        ..0 => format!("{} PRECEDING", place.unsigned_abs()),
                        _ => format!("{place} FOLLOWING"),
                    };
                    Ok((side, place))
                };
                let (start, first) = bound(from, "PRECEDING")?;
                let (end, last) = bound(to, "FOLLOWING")?;
                if *from != "*" && *to != "*" && first > last {
                    return Err(unsupported());
                }
                let window = if *from == "*" && *to == "*" {
                    mark
                } else {
                    format!("{ordered} ROWS BETWEEN {start} AND {end}")
                };
                (format!("{function}({x}) OVER ({window})"), kind)
            }
            _ => return Err(unsupported()),
        };
        let mut tests = Vec::new();
        for (is_needed, reversed) in [(before, false), (after, true)] {
            if is_needed && !every.is_empty() {
                let sorted = self.order(&along, reversed);
                tests.push(format!(
                    "row_number() OVER ({}ORDER BY {sorted})=dense_rank() OVER ({}ORDER BY {sorted})",
                    self.partition(&[&along]),
                    self.partition(&[&along, &every])
                ));
            }
        }
        let sql = if tests.is_empty() {
            sql
        } else {
            format!(
                "CASE WHEN {} THEN {sql} ELSE {INCOMPLETE} END",
                tests.join(" AND ")
            )
        };
        Ok(self.add(sql, level, kind))
    }
}

impl Along {
    pub(crate) fn names(&self) -> &[String] {
        &self.names
    }
    pub(crate) fn compile(
        &self,
        statement: &str,
        kinds: Vec<Option<T>>,
        query: &QuerySpec,
        params: &mut Bindings,
    ) -> ServiceResult<(String, String)> {
        let mut layers = Layers {
            query,
            params,
            orders: &self.orders,
            fields: BTreeMap::new(),
            levels: BTreeMap::new(),
            layers: Vec::new(),
            made: BTreeMap::new(),
        };
        for (index, kind) in kinds.into_iter().enumerate() {
            layers.declare(&column(index), kind);
        }
        let mut shown = Vec::new();
        for (e, name) in self.select.iter().zip(&self.names) {
            let text = if e.kind == "field_ref" {
                ident(&e.name)?
            } else {
                let e = layers.lower(e)?;
                layers.sql().expr(&e)?
            };
            shown.push(format!("({text}) AS {}", ident(name)?));
        }
        let mut tests = Vec::new();
        for p in &self.having {
            let mut e = layers.lower(&p.expression)?;
            if e.kind != "field_ref" {
                let (text, kind, level) = layers.read(&e)?;
                e = layers.add(text, level, kind);
            }
            let p = Predicate {
                expression: e,
                ..p.clone()
            };
            tests.push(format!("({})", layers.sql().filter(&p)?));
        }
        let mut ctes = vec![format!("{ROWS} AS ({statement})")];
        let mut rows = ROWS.to_owned();
        for (level, columns) in layers.layers.iter().enumerate() {
            let next = format!("{ROWS}{level}");
            ctes.push(format!(
                "{next} AS (SELECT *,{} FROM {rows})",
                columns.join(",")
            ));
            rows = next;
        }
        let tests = if tests.is_empty() {
            String::new()
        } else {
            format!(" WHERE {}", tests.join(" AND "))
        };
        let mut order: Vec<_> = self
            .sorts
            .iter()
            .map(|(index, is_desc)| {
                let direction = if *is_desc {
                    "DESC NULLS FIRST"
                } else {
                    "ASC NULLS LAST"
                };
                format!("{} {direction}", index + 1)
            })
            .collect();
        order.extend((0..self.orders.len()).map(column));
        Ok((
            ctes.join(","),
            format!(
                "SELECT {} FROM {rows}{tests} ORDER BY {}",
                shown.join(","),
                order.join(",")
            ),
        ))
    }
}
