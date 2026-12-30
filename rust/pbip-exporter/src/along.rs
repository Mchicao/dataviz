use crate::conversions::value_type;
use crate::dax::{Fidelity, bracket_column, formula_to_dax, fragment_to_dax, quote_table};
use crate::model::{Expression, Metric, py_repr_str};
use std::collections::HashMap;

type Refused<T> = Result<T, String>;
type NamedValues = Vec<(String, String)>;
pub(crate) type Metrics<'a> = HashMap<&'a str, &'a Metric>;

const MAX_OPENED: usize = 32;
const FUNCTION: &str = "a table calculation uses a function without an exact DAX form";
const INCOMPLETE: &str = "This table calculation needs a value in every cell that it crosses";
const SINGLE: &str = "A single value has no percentile rank";

#[derive(Clone, Debug)]
pub(crate) struct Column {
    pub name: String,
    pub shown_name: String,
    pub expression: Option<Expression>,
    pub keeps_order: bool,
}

#[derive(Clone, Debug)]
pub(crate) struct Sort {
    pub expression: Expression,
    pub is_desc: bool,
}

#[derive(Clone, Debug)]
pub(crate) struct Sheet {
    pub table: String,
    pub columns: Vec<Column>,
    pub sorts: Vec<Sort>,
}

#[derive(Clone)]
enum Order {
    Column(usize),
    Listed(Expression),
    Total(usize, Expression),
    Value(Expression),
}

struct Function {
    op: String,
    value: Option<Expression>,
    decimal: bool,
    is_nested: bool,
}

struct Writer<'a> {
    sheet: &'a Sheet,
    metrics: &'a Metrics<'a>,
    along: Vec<usize>,
    every: Vec<usize>,
    values: Vec<String>,
    lines: Vec<String>,
    functions: Vec<Function>,
    is_placed: bool,
    before: bool,
    after: bool,
}

pub(crate) fn is_along(expression: &Expression) -> bool {
    expression.kind == "window" && expression.op.starts_with("along:")
}

fn is_reading(expression: &Expression, metrics: &Metrics<'_>, depth: usize) -> bool {
    visit(expression, metrics, depth, &mut HashMap::new())
}

fn visit(
    expression: &Expression,
    metrics: &Metrics<'_>,
    depth: usize,
    visited: &mut HashMap<String, usize>,
) -> bool {
    is_along(expression)
        || (expression.kind == "measure_ref"
            && depth < MAX_OPENED
            && visited
                .get(&expression.name)
                .is_none_or(|previous| depth < *previous)
            && metrics.get(expression.name.as_str()).is_some_and(|metric| {
                visited.insert(expression.name.clone(), depth);
                visit(&metric.expression, metrics, depth + 1, visited)
            }))
        || expression
            .children
            .iter()
            .any(|child| visit(child, metrics, depth, visited))
}

pub(crate) fn reads_along(metric: &Metric, metrics: &Metrics<'_>) -> bool {
    is_reading(&metric.expression, metrics, 0)
}

fn opened(
    expression: &Expression,
    table: &str,
    metrics: &Metrics<'_>,
    depth: usize,
) -> Refused<Expression> {
    if !is_reading(expression, metrics, depth) {
        return Ok(expression.clone());
    }
    if expression.kind == "measure_ref"
        && let Some(metric) = metrics.get(expression.name.as_str())
    {
        if !metric.entity.is_empty() && metric.entity != table {
            return Err("a table calculation reads a measure of another table".into());
        }
        return opened(&metric.expression, table, metrics, depth + 1);
    }
    let mut out = expression.clone();
    out.children = expression
        .children
        .iter()
        .map(|child| opened(child, table, metrics, depth))
        .collect::<Refused<_>>()?;
    Ok(out)
}

pub(crate) fn is_alike(left: &Expression, right: &Expression) -> bool {
    left.kind == right.kind
        && left.name == right.name
        && left.op == right.op
        && left.value == right.value
        && (left.entity == right.entity || left.entity.is_empty() || right.entity.is_empty())
        && left.children.len() == right.children.len()
        && left
            .children
            .iter()
            .zip(&right.children)
            .all(|(left, right)| is_alike(left, right))
}

fn reads_field(expression: &Expression, name: &str) -> bool {
    (expression.kind == "field_ref" && expression.name == name)
        || expression
            .children
            .iter()
            .any(|child| reads_field(child, name))
}

fn reads_window(expression: &Expression) -> bool {
    expression.kind == "window" || expression.children.iter().any(reads_window)
}

pub(crate) fn is_aggregated(expression: &Expression) -> bool {
    match expression.kind.as_str() {
        "agg" | "lod" | "modify" | "measure_ref" | "literal" | "parameter_ref" => true,
        _ => !expression.children.is_empty() && expression.children.iter().all(is_aggregated),
    }
}

fn is_counted(expression: &Expression, metrics: &Metrics<'_>, depth: usize) -> bool {
    match (expression.kind.as_str(), expression.children.first()) {
        ("agg", Some(operand)) if matches!(operand.kind.as_str(), "agg" | "measure_ref") => {
            is_counted(operand, metrics, depth)
        }
        ("agg", _) => expression.name.starts_with("count"),
        ("measure_ref", _) => {
            depth < MAX_OPENED
                && metrics
                    .get(expression.name.as_str())
                    .is_some_and(|metric| is_counted(&metric.expression, metrics, depth + 1))
        }
        _ => false,
    }
}

fn data_type(expression: &Expression, metrics: &Metrics<'_>, depth: usize) -> &'static str {
    let known = |kind| match kind {
        "text" => "string",
        "number" => "decimal",
        "truth" => "boolean",
        "date" => "date",
        "moment" => "timestamp",
        _ => "unknown",
    };
    match (expression.kind.as_str(), expression.children.first()) {
        ("measure_ref", _) if depth < MAX_OPENED => {
            metrics
                .get(expression.name.as_str())
                .map_or("unknown", |metric| match metric.data_type.as_str() {
                    "string" => "string",
                    "integer" => "integer",
                    "decimal" => "decimal",
                    "boolean" => "boolean",
                    "date" => "date",
                    "datetime" | "timestamp" | "time" => "timestamp",
                    _ => data_type(&metric.expression, metrics, depth + 1),
                })
        }
        ("agg", _) if expression.name.starts_with("count") => "integer",
        _ if expression.data_type == "integer" => "integer",
        ("agg", Some(value))
            if matches!(expression.name.as_str(), "sum" | "min" | "max")
                && value.data_type == "integer" =>
        {
            "integer"
        }
        ("window", Some(value))
            if ["lookup", "min", "max", "total"]
                .iter()
                .any(|name| expression.op.split(':').next() == Some(*name)) =>
        {
            data_type(value, metrics, depth)
        }
        ("window", _) => "decimal",
        _ => known(value_type(expression)),
    }
}

fn bound(name: String, data_type: &str) -> Expression {
    Expression {
        kind: "bound".into(),
        value: serde_json::Value::Null,
        data_type: data_type.into(),
        name,
        entity: String::new(),
        op: String::new(),
        distinct: false,
        children: Vec::new(),
    }
}

fn check_exact(expression: &Expression, metrics: &Metrics<'_>, depth: usize) -> Refused<()> {
    if depth > MAX_OPENED {
        return Err("a table calculation reads a measure that reads itself".into());
    }
    if expression.kind == "measure_ref"
        && let Some(metric) = metrics.get(expression.name.as_str())
    {
        let (_, notes) = formula_to_dax(&metric.expression, &metric.entity, "")
            .map_err(|error| error.message)?;
        if notes.fidelity != Fidelity::Exact {
            return Err(format!(
                "a table calculation reads {}, which has no exact DAX form",
                py_repr_str(&metric.name)
            ));
        }
        return check_exact(&metric.expression, metrics, depth + 1);
    }
    expression
        .children
        .iter()
        .try_for_each(|child| check_exact(child, metrics, depth))
}

fn exact_dax(expression: &Expression, table: &str) -> Refused<String> {
    let (dax, notes) = fragment_to_dax(expression, table).map_err(|error| error.message)?;
    if notes.fidelity == Fidelity::Exact {
        Ok(dax)
    } else {
        Err(notes.texts.join("; "))
    }
}

impl Sheet {
    fn dax(&self, column: usize) -> String {
        format!(
            "{}{}",
            quote_table(&self.table),
            bracket_column(&self.columns[column].name)
        )
    }

    fn listed(&self, columns: &[usize]) -> String {
        columns
            .iter()
            .map(|column| self.dax(*column))
            .collect::<Vec<_>>()
            .join(", ")
    }

    fn position(&self, expression: &Expression) -> Option<usize> {
        self.columns.iter().position(|column| {
            (expression.kind == "field_ref"
                && expression.name == column.shown_name
                && (expression.entity.is_empty() || expression.entity == self.table))
                || column
                    .expression
                    .as_ref()
                    .is_some_and(|own| is_alike(own, expression))
        })
    }

    fn sorted_column(&self, expression: &Expression) -> Refused<Option<usize>> {
        let is_listed = expression.kind == "agg"
            && expression.name == "min"
            && expression
                .children
                .first()
                .is_some_and(|rank| rank.kind == "conditional");
        let is_total = expression.kind == "lod" && expression.name == "exclude";
        if !is_listed && !is_total {
            return Ok(None);
        }
        let others: Vec<Option<usize>> = if is_total {
            expression.children[1..]
                .iter()
                .map(|other| self.position(other))
                .collect()
        } else {
            Vec::new()
        };
        let found: Vec<usize> = (0..self.columns.len())
            .filter(|index| {
                if is_total {
                    !others.contains(&Some(*index))
                } else {
                    reads_field(expression, &self.columns[*index].shown_name)
                }
            })
            .collect();
        match found.as_slice() {
            [column] if is_total || self.columns[*column].expression.is_none() => Ok(Some(*column)),
            [_] | [] if self.columns.len() == 1 => Ok(None),
            _ => Err("the order of the sheet cannot be told for each field".into()),
        }
    }

    fn orders(&self) -> Refused<Vec<Vec<(Order, bool)>>> {
        let mut orders: Vec<Vec<(Order, bool)>> = vec![Vec::new(); self.columns.len()];
        let mut pending = Vec::new();
        for sort in &self.sorts {
            if let Some(column) = self.position(&sort.expression) {
                orders[column].append(&mut pending);
                orders[column].push((Order::Column(column), sort.is_desc));
            } else if let Some(column) = self.sorted_column(&sort.expression)? {
                let order = if sort.expression.kind == "lod" {
                    Order::Total(column, sort.expression.children[0].clone())
                } else {
                    Order::Listed(sort.expression.clone())
                };
                orders[column].push((order, sort.is_desc));
            } else {
                pending.push((Order::Value(sort.expression.clone()), sort.is_desc));
            }
        }
        if let [order] = orders.as_mut_slice() {
            order.append(&mut pending);
        }
        for (column, order) in orders.iter_mut().enumerate() {
            if order
                .iter()
                .all(|(key, _)| !matches!(key, Order::Column(known) if *known == column))
            {
                order.push((Order::Column(column), false));
            }
        }
        Ok(orders)
    }
}

fn steady(value: &str) -> String {
    format!(
        "(VAR __raw = {value} RETURN IF(__raw = 0, 0, ROUND(__raw, MIN(15, 14 - INT(LOG10(ABS(__raw)))))))"
    )
}

fn with_columns(rows: &str, columns: &[(String, String)]) -> String {
    if columns.is_empty() {
        return rows.to_owned();
    }
    let added: Vec<String> = columns
        .iter()
        .map(|(name, dax)| format!("\"{name}\", {dax}"))
        .collect();
    format!("ADDCOLUMNS({rows}, {})", added.join(", "))
}

fn ranked(
    rows: &str,
    method: &str,
    direction: &str,
    value: &str,
    decimal: bool,
) -> Refused<String> {
    let (first, same) = match direction {
        "asc" => ("<", "<="),
        "desc" => (">", ">="),
        _ => return Err(FUNCTION.into()),
    };
    let ahead = format!("FILTER(__ranked, [@r] {first} __of)");
    let place = match method {
        "competition" => format!("COUNTROWS({ahead}) + 1"),
        "dense" => format!("COUNTROWS(DISTINCT(SELECTCOLUMNS({ahead}, \"@r\", [@r]))) + 1"),
        "modified" => format!("COUNTROWS(FILTER(__ranked, [@r] {same} __of))"),
        "unique" => format!(
            "COUNTROWS(FILTER(__ranked, [@r] {first} __of || ([@r] = __of && [@n] < __at))) + 1"
        ),
        "percentile" => format!(
            "IF(COUNTROWS(__ranked) = 1, ERROR(\"{SINGLE}\"), DIVIDE(COUNTROWS(FILTER(__ranked, [@r] {same} __of)) - 1, COUNTROWS(__ranked) - 1))"
        ),
        _ => return Err(FUNCTION.into()),
    };
    let at = if method == "unique" {
        "VAR __at = [@n] "
    } else {
        ""
    };
    let steady = if decimal {
        steady(value)
    } else {
        value.to_owned()
    };
    Ok(format!(
        "({at}VAR __own = {value} VAR __of = IF(ISBLANK(__own), BLANK(), {steady}) VAR __ranked = ADDCOLUMNS(FILTER({rows}, NOT ISBLANK({value})), \"@r\", {steady}) RETURN IF(ISBLANK(__own), BLANK(), {place}))"
    ))
}

fn shifted(from: i64) -> String {
    match from {
        0 => "__at".into(),
        ..0 => format!("__at - {}", from.unsigned_abs()),
        _ => format!("__at + {from}"),
    }
}

fn function_dax(rows: &str, op: &str, value: Option<&str>, decimal: bool) -> Refused<String> {
    let parts: Vec<&str> = op.split(':').collect();
    let number = |text: &str| text.parse::<i64>().map_err(|_| FUNCTION.to_owned());
    Ok(match (parts.as_slice(), value) {
        (["index"], None) => "[@n]".into(),
        (["first"], None) => "1 - [@n]".into(),
        (["last"], None) => format!("COUNTROWS({rows}) - [@n]"),
        (["size"], None) => format!("COUNTROWS({rows})"),
        (["lookup", "first"], Some(value)) => format!("MAXX(FILTER({rows}, [@n] = 1), {value})"),
        (["lookup", "last"], Some(value)) => {
            format!("MAXX(FILTER({rows}, [@n] = COUNTROWS({rows})), {value})")
        }
        (["lookup", offset], Some(value)) => format!(
            "(VAR __at = [@n] RETURN MAXX(FILTER({rows}, [@n] = {}), {value}))",
            shifted(number(offset)?)
        ),
        (["rank", method, direction], Some(value)) => {
            ranked(rows, method, direction, value, decimal)?
        }
        ([aggregate, from, to], Some(value)) => {
            let iterator = match *aggregate {
                "sum" => "SUMX",
                "avg" => "AVERAGEX",
                "min" => "MINX",
                "max" => "MAXX",
                "median" => "MEDIANX",
                "count" => "COUNTX",
                "product" => "PRODUCTX",
                _ => return Err(FUNCTION.into()),
            };
            let mut tests = Vec::new();
            if *from != "*" {
                tests.push(format!("[@n] >= {}", shifted(number(from)?)));
            }
            if *to != "*" {
                tests.push(format!("[@n] <= {}", shifted(number(to)?)));
            }
            let bounded = !tests.is_empty();
            if *aggregate == "median" {
                tests.push(format!("NOT ISBLANK({value})"));
            }
            let found = if tests.is_empty() {
                format!("{iterator}({rows}, {value})")
            } else {
                format!(
                    "{iterator}(FILTER({rows}, {}), {value})",
                    tests.join(" && ")
                )
            };
            let found = if *aggregate == "count" {
                format!("COALESCE({found}, 0)")
            } else {
                found
            };
            if !bounded {
                found
            } else {
                format!("(VAR __at = [@n] RETURN {found})")
            }
        }
        _ => return Err(FUNCTION.into()),
    })
}

impl Writer<'_> {
    fn value_dax(&self, expression: &Expression) -> Refused<String> {
        if reads_window(expression) || !is_aggregated(expression) {
            return Err(FUNCTION.into());
        }
        check_exact(expression, self.metrics, 0)?;
        let dax = exact_dax(expression, &self.sheet.table)?;
        let dax = if expression.kind == "measure_ref" {
            dax
        } else {
            format!("CALCULATE({dax})")
        };
        Ok(if is_counted(expression, self.metrics, 0) {
            format!("COALESCE({dax}, 0)")
        } else {
            dax
        })
    }

    fn data_type(&self, expression: &Expression) -> &'static str {
        data_type(expression, self.metrics, 0)
    }

    fn placed_value(&mut self, dax: String, data_type: &str) -> Expression {
        let index = self
            .values
            .iter()
            .position(|known| *known == dax)
            .unwrap_or_else(|| {
                self.values.push(dax);
                self.values.len() - 1
            });
        bound(format!("[@v{index}]"), data_type)
    }

    fn filters(&self, left_out: &[&[usize]]) -> String {
        let mut filters = vec!["ALLSELECTED()".to_owned()];
        filters.extend(
            (0..self.sheet.columns.len())
                .filter(|column| left_out.iter().all(|columns| !columns.contains(column)))
                .map(|column| format!("VALUES({})", self.sheet.dax(column))),
        );
        filters.join(", ")
    }

    fn total(&mut self, value: &Expression) -> Refused<Expression> {
        let dax = self.value_dax(value)?;
        let name = format!("__t{}", self.lines.len());
        let filters = self.filters(&[&self.along[..]]);
        self.lines
            .push(format!("VAR {name} = CALCULATE({dax}, {filters})"));
        Ok(bound(name, self.data_type(value)))
    }

    fn mark(&mut self, op: &str) -> Refused<()> {
        let parts: Vec<&str> = op.split(':').collect();
        let (before, after, is_placed) = match parts.as_slice() {
            ["index" | "first"] | ["lookup", "first"] => (true, false, true),
            ["last"] | ["lookup", "last"] => (false, true, true),
            ["size"] => (true, true, false),
            ["lookup", offset] => {
                let offset: i64 = offset.parse().map_err(|_| FUNCTION)?;
                (offset < 0, offset > 0, true)
            }
            ["rank", method, _] => (false, false, *method == "unique"),
            [_, from, to] => {
                let place = |text: &str| -> Refused<i64> {
                    if text == "*" {
                        Ok(0)
                    } else {
                        text.parse().map_err(|_| FUNCTION.into())
                    }
                };
                let (first, last) = (place(from)?, place(to)?);
                if *from != "*" && *to != "*" && first > last {
                    return Err(FUNCTION.into());
                }
                (
                    first < 0 || last < 0,
                    first > 0 || last > 0,
                    *from != "*" || *to != "*",
                )
            }
            _ => return Err(FUNCTION.into()),
        };
        self.before |= before;
        self.after |= after;
        self.is_placed |= is_placed;
        Ok(())
    }

    fn lower(&mut self, expression: &Expression, is_nested: bool) -> Refused<Expression> {
        if expression.kind == "window" {
            let value = match expression.children.as_slice() {
                [] => None,
                [value] => Some(value),
                _ => return Err("a table calculation inside another cannot be exact".into()),
            };
            if expression.op == "total" {
                return self.total(value.ok_or(FUNCTION)?);
            }
            let kind = value.map(|value| self.data_type(value));
            let is_number = matches!(kind, None | Some("integer" | "decimal" | "unknown"));
            let is_moved = expression.op.starts_with("lookup:");
            if !is_number && !(is_moved && kind != Some("boolean")) {
                return Err(FUNCTION.into());
            }
            let value = value.map(|value| self.lower(value, true)).transpose()?;
            if expression.op == "lookup:0" {
                return value.ok_or_else(|| FUNCTION.into());
            }
            self.mark(&expression.op)?;
            self.functions.push(Function {
                op: expression.op.clone(),
                decimal: kind != Some("integer"),
                value,
                is_nested,
            });
            return Ok(bound(
                format!("[@w{}]", self.functions.len() - 1),
                self.data_type(expression),
            ));
        }
        if let Some(column) = self.sheet.position(expression) {
            let dax = self.sheet.dax(column);
            let data_type = self.data_type(expression);
            return Ok(self.placed_value(dax, data_type));
        }
        match expression.kind.as_str() {
            "literal" | "parameter_ref" => return Ok(expression.clone()),
            "agg" | "lod" | "modify" | "measure_ref" => {
                let dax = self.value_dax(expression)?;
                let data_type = self.data_type(expression);
                return Ok(self.placed_value(dax, data_type));
            }
            _ if expression.children.is_empty() => return Err(FUNCTION.into()),
            _ => {}
        }
        let mut out = expression.clone();
        out.children = expression
            .children
            .iter()
            .map(|child| self.lower(child, is_nested))
            .collect::<Refused<_>>()?;
        Ok(out)
    }

    fn ordered(&mut self) -> Refused<(String, NamedValues, bool)> {
        let orders = self.sheet.orders()?;
        let mut added: NamedValues = Vec::new();
        let mut by = Vec::new();
        let mut reads_values = false;
        for column in self.along.clone() {
            for (order, is_desc) in &orders[column] {
                let direction = if *is_desc {
                    "DESC BLANKS LAST"
                } else {
                    "ASC BLANKS FIRST"
                };
                let name = format!("@o{}", added.len());
                let (value, dax) = match order {
                    Order::Column(own) => {
                        if !self.sheet.columns[*own].keeps_order {
                            return Err(format!(
                                "Power BI can order the text of {} in another way",
                                py_repr_str(&self.sheet.columns[*own].shown_name)
                            ));
                        }
                        by.push(format!("{}, {direction}", self.sheet.dax(*own)));
                        continue;
                    }
                    Order::Listed(value) => (value, self.value_dax(value)?),
                    Order::Value(value) => {
                        reads_values = true;
                        (value, self.value_dax(value)?)
                    }
                    Order::Total(own, value) => {
                        let dax = self.value_dax(value)?;
                        let key = self.sheet.dax(*own);
                        let totals = format!("__s{}", self.lines.len());
                        self.lines.push(format!(
                            "VAR {totals} = CALCULATETABLE(ADDCOLUMNS(SUMMARIZE({}, {key}), \"@s\", {dax}), ALLSELECTED())",
                            quote_table(&self.sheet.table)
                        ));
                        (
                            value,
                            format!(
                                "(VAR __key = {key} RETURN MAXX(FILTER({totals}, {key} == __key), [@s]))"
                            ),
                        )
                    }
                };
                if !matches!(self.data_type(value), "integer" | "decimal" | "unknown") {
                    return Err("a table calculation follows an order by text or dates".into());
                }
                by.push(format!("[{name}], {direction}"));
                added.push((name, dax));
            }
        }
        Ok((format!("ORDERBY({})", by.join(", ")), added, reads_values))
    }

    fn write(mut self, body: &Expression) -> Refused<String> {
        let kind = self.data_type(body);
        let body = self.lower(body, false)?;
        let table = quote_table(&self.sheet.table);
        let is_checked = !self.every.is_empty() && (self.before || self.after);
        self.is_placed |= is_checked;
        let (order, order_columns, reads_values) = if self.is_placed {
            self.ordered()?
        } else {
            (String::new(), Vec::new(), false)
        };
        if is_checked && reads_values {
            return Err("a table calculation across missing cells follows a measure".into());
        }
        let every_column: Vec<usize> = (0..self.sheet.columns.len()).collect();
        let mut columns: Vec<(String, String)> = self
            .values
            .iter()
            .enumerate()
            .map(|(index, dax)| (format!("@v{index}"), dax.clone()))
            .collect();
        columns.extend(order_columns.iter().cloned());
        let grouped = format!("SUMMARIZE({table}, {})", self.sheet.listed(&every_column));
        let mut lines = Vec::new();
        let mut own = Vec::new();
        for column in &self.along {
            let key = self.sheet.dax(*column);
            lines.push(format!("VAR __c{column} = SELECTEDVALUE({key})"));
            own.push(format!("{key} == __c{column}"));
        }
        let own = own.join(" && ");
        lines.append(&mut self.lines);
        lines.push(format!(
            "VAR __rows = CALCULATETABLE({}, {})",
            with_columns(&grouped, &columns),
            self.filters(&[&self.along[..]])
        ));
        let mut rows = "__rows".to_owned();
        if self.is_placed {
            lines.push(format!(
                "VAR __placed = ADDCOLUMNS(__rows, \"@n\", ROWNUMBER(__rows, {order}))"
            ));
            rows = "__placed".to_owned();
        }
        let mut shown = Vec::new();
        for (index, function) in self.functions.iter().enumerate() {
            let value = function
                .value
                .as_ref()
                .map(|value| exact_dax(value, &self.sheet.table))
                .transpose()?;
            let name = format!("@w{index}");
            if function.is_nested {
                let dax = function_dax(&rows, &function.op, value.as_deref(), function.decimal)?;
                let next = format!("__rows{index}");
                lines.push(format!(
                    "VAR {next} = ADDCOLUMNS({rows}, \"{name}\", {dax})"
                ));
                rows = next;
            } else {
                shown.push((name, function, value));
            }
        }
        let shown = shown
            .into_iter()
            .map(|(name, function, value)| {
                Ok((
                    name,
                    function_dax(&rows, &function.op, value.as_deref(), function.decimal)?,
                ))
            })
            .collect::<Refused<Vec<_>>>()?;
        lines.push(format!("VAR __own_row = FILTER({rows}, {own})"));
        lines.push(format!(
            "VAR __shown = {}",
            with_columns("__own_row", &shown)
        ));
        let body = exact_dax(&body, &self.sheet.table)?;
        let mut result = if kind == "boolean" {
            lines.push(format!(
                "VAR __flag = MAXX(__shown, (VAR __is = {body} RETURN IF(ISBLANK(__is), BLANK(), IF(__is, 1, 0))))"
            ));
            "IF(ISBLANK(__flag), BLANK(), __flag = 1)".to_owned()
        } else {
            format!("MAXX(__shown, {body})")
        };
        if is_checked {
            let cells = format!("SUMMARIZE({table}, {})", self.sheet.listed(&self.along));
            lines.push(format!(
                "VAR __cells = CALCULATETABLE({}, {})",
                with_columns(&cells, &order_columns),
                self.filters(&[&self.along[..], &self.every[..]])
            ));
            lines.push(format!(
                "VAR __every = ADDCOLUMNS(__cells, \"@m\", ROWNUMBER(__cells, {order}))"
            ));
            lines.push("VAR __at_row = MAXX(__own_row, [@n])".to_owned());
            lines.push(format!(
                "VAR __at_cell = MAXX(FILTER(__every, {own}), [@m])"
            ));
            let mut tests = Vec::new();
            if self.before {
                tests.push("__at_row <> __at_cell".to_owned());
            }
            if self.after {
                tests.push(
                    "COUNTROWS(__rows) - __at_row <> COUNTROWS(__cells) - __at_cell".to_owned(),
                );
            }
            result = format!(
                "IF({}, ERROR(\"{INCOMPLETE}\"), {result})",
                tests.join(" || ")
            );
        }
        let scope: Vec<String> = every_column
            .iter()
            .map(|column| format!("ISINSCOPE({})", self.sheet.dax(*column)))
            .collect();
        Ok(format!(
            "IF({},\n{}\nRETURN {result}\n)",
            scope.join(" && "),
            lines.join("\n")
        ))
    }
}

fn written(expression: &Expression, sheet: &Sheet, metrics: &Metrics<'_>) -> Refused<Expression> {
    if !is_along(expression) {
        if expression.kind == "window" {
            return Err(FUNCTION.into());
        }
        if !reads_window(expression) {
            check_exact(expression, metrics, 0)?;
        }
        let mut out = expression.clone();
        out.children = expression
            .children
            .iter()
            .map(|child| {
                if expression.kind == "binary" && child.kind == "measure_ref" {
                    let mut typed = child.clone();
                    typed.data_type = data_type(child, metrics, 0).into();
                    return Ok(typed);
                }
                written(child, sheet, metrics)
            })
            .collect::<Refused<_>>()?;
        return Ok(out);
    }
    let count: usize = expression.op["along:".len()..]
        .parse()
        .map_err(|_| FUNCTION)?;
    let [body, dimensions @ ..] = expression.children.as_slice() else {
        return Err(FUNCTION.into());
    };
    if !(1..=dimensions.len()).contains(&count) {
        return Err(FUNCTION.into());
    }
    let mut along = dimensions
        .iter()
        .map(|dimension| {
            sheet.position(dimension).ok_or_else(|| {
                "a table calculation runs along a field that the visual does not show".to_owned()
            })
        })
        .collect::<Refused<Vec<_>>>()?;
    let every = along.split_off(count);
    let kind = data_type(body, metrics, 0);
    let writer = Writer {
        sheet,
        metrics,
        along,
        every,
        values: Vec::new(),
        lines: Vec::new(),
        functions: Vec::new(),
        is_placed: false,
        before: false,
        after: false,
    };
    Ok(bound(writer.write(body)?, kind))
}

pub(crate) fn measure_dax(
    metric: &Metric,
    sheet: &Sheet,
    metrics: &Metrics<'_>,
) -> Refused<String> {
    if !metric.entity.is_empty() && metric.entity != sheet.table {
        return Err("a table calculation runs along fields of another table".into());
    }
    let expression = opened(&metric.expression, &sheet.table, metrics, 0)?;
    exact_dax(&written(&expression, sheet, metrics)?, &sheet.table)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shared_measures_are_visited_once() {
        let chain: Vec<Metric> = (0..=30)
            .map(|i| {
                let child = serde_json::json!({"kind":"measure_ref","name":format!("M{}", i - 1)});
                let expression = if i == 0 {
                    serde_json::json!({"kind":"literal","value":1})
                } else {
                    serde_json::json!({"kind":"binary","op":"add","children":[child,child]})
                };
                serde_json::from_value(
                    serde_json::json!({"name":format!("M{i}"),"expression":expression}),
                )
                .unwrap()
            })
            .collect();
        let metrics = chain.iter().map(|m| (m.name.as_str(), m)).collect();
        let mut visited = HashMap::new();
        assert!(!visit(&chain[30].expression, &metrics, 0, &mut visited));
        assert_eq!(visited.len(), 30);
    }
}
