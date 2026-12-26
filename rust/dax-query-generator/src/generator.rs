use crate::model::{Expr, Fail, Predicate, Request, Res, Scalar, Visual, Work, python_repr_f64};
use std::collections::{HashMap, HashSet};

pub struct VisualDaxQuery {
    pub visual_id: String,
    pub measure: String,
    pub dax: String,
}

enum VisualErr {
    Skip,
    Reject(&'static str),
}

impl From<Fail> for VisualErr {
    fn from(value: Fail) -> Self {
        match value {
            Fail::Reject(code) => Self::Reject(code),
        }
    }
}

fn binary_dax(op: &str) -> Option<&'static str> {
    match op {
        "add" => Some("+"),
        "sub" => Some("-"),
        "mul" => Some("*"),
        "div" => Some("/"),
        "concat" => Some("&"),
        "eq" => Some("="),
        "ne" => Some("<>"),
        "lt" => Some("<"),
        "le" => Some("<="),
        "gt" => Some(">"),
        "ge" => Some(">="),
        "and" => Some("&&"),
        "or" => Some("||"),
        _ => None,
    }
}

fn predicate_symbol(op: &str) -> Option<&'static str> {
    match op {
        "eq" => Some("="),
        "ne" => Some("<>"),
        "gt" => Some(">"),
        "gte" => Some(">="),
        "lt" => Some("<"),
        "lte" => Some("<="),
        _ => None,
    }
}

fn agg_dax(name: &str) -> Option<&'static str> {
    match name {
        "sum" => Some("SUM"),
        "avg" => Some("AVERAGE"),
        "count" => Some("COUNT"),
        "count_distinct" => Some("DISTINCTCOUNT"),
        "min" => Some("MIN"),
        "max" => Some("MAX"),
        "median" => Some("MEDIAN"),
        _ => None,
    }
}

fn func_dax(name: &str) -> Option<&'static str> {
    match name {
        "abs" => Some("ABS"),
        "round" => Some("ROUND"),
        "floor" => Some("FLOOR"),
        "ceil" => Some("CEILING"),
        "coalesce" => Some("COALESCE"),
        "is_blank" => Some("ISBLANK"),
        "lower" => Some("LOWER"),
        "upper" => Some("UPPER"),
        "substring" => Some("MID"),
        "length" => Some("LEN"),
        "trim" => Some("TRIM"),
        "year" => Some("YEAR"),
        "month" => Some("MONTH"),
        "day" => Some("DAY"),
        "quarter" => Some("QUARTER"),
        "date_add" => Some("DATEADD"),
        "date_diff" => Some("DATEDIFF"),
        "today" => Some("TODAY"),
        "now" => Some("NOW"),
        "contains" => Some("CONTAINSSTRING"),
        "to_string" => Some("FORMAT"),
        _ => None,
    }
}

pub fn quote(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('\'');
    for ch in text.chars() {
        if ch == '\'' {
            out.push_str("''");
        } else {
            out.push(ch);
        }
    }
    out.push('\'');
    out
}

pub fn quote_string(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('"');
    for ch in text.chars() {
        if ch == '"' {
            out.push_str("\"\"");
        } else {
            out.push(ch);
        }
    }
    out.push('"');
    out
}

fn literal_dax(scalar: &Scalar) -> String {
    match scalar {
        Scalar::Null => "BLANK()".to_owned(),
        Scalar::Bool(true) => "TRUE()".to_owned(),
        Scalar::Bool(false) => "FALSE()".to_owned(),
        Scalar::Int(raw) => raw.clone(),
        Scalar::Float(val) => python_repr_f64(*val),
        Scalar::NonFinite(nf) => nf.as_str().to_owned(),
        Scalar::Str(s) => quote_string(s),
    }
}

fn field_ref_dax(entity: &str, name: &str) -> String {
    if entity.is_empty() {
        format!("[{name}]")
    } else {
        format!("{}[{name}]", quote(entity))
    }
}

fn expression_dax(expr: &Expr, work: &mut Work) -> Result<String, VisualErr> {
    work.tick()?;
    match expr.kind.as_str() {
        "literal" => Ok(literal_dax(&expr.value)),
        "field_ref" => Ok(field_ref_dax(&expr.entity, &expr.name)),
        "parameter_ref" | "measure_ref" => Ok(format!("[{}]", expr.name)),
        "unary" => {
            let Some(child) = expr.children.first() else {
                return Err(VisualErr::Reject("invalid_unary_expr"));
            };
            let operand = expression_dax(child, work)?;
            if expr.op == "neg" {
                Ok(format!("-{operand}"))
            } else {
                Ok(format!("NOT {operand}"))
            }
        }
        "binary" => {
            if expr.children.len() != 2 {
                return Err(VisualErr::Skip);
            }
            let left = expression_dax(&expr.children[0], work)?;
            let right = expression_dax(&expr.children[1], work)?;
            let op = binary_dax(&expr.op).ok_or(VisualErr::Skip)?;
            Ok(format!("({left} {op} {right})"))
        }
        "func" => {
            let name = func_dax(&expr.name).ok_or(VisualErr::Skip)?;
            let mut args = Vec::with_capacity(expr.children.len());
            for child in &expr.children {
                args.push(expression_dax(child, work)?);
            }
            Ok(format!("{name}({})", args.join(", ")))
        }
        "agg" => {
            let agg_name = agg_dax(&expr.name).ok_or(VisualErr::Skip)?;
            let Some(first) = expr.children.first() else {
                return Err(VisualErr::Reject("invalid_agg_expr"));
            };
            let agg = format!("{agg_name}({})", expression_dax(first, work)?);
            if expr.children.len() == 2 {
                let filter = expression_dax(&expr.children[1], work)?;
                Ok(format!("CALCULATE({agg}, {filter})"))
            } else {
                Ok(agg)
            }
        }
        "modify" => {
            let Some(first) = expr.children.first() else {
                return Err(VisualErr::Reject("invalid_modify_expr"));
            };
            let body = expression_dax(first, work)?;
            if !expr.name.is_empty() {
                let function =
                    dataviz_pbip_dax::modifier(&expr.name, &expr.entity, &expr.children, |e| {
                        (&e.kind, &e.op, &e.children)
                    })
                    .ok_or(VisualErr::Reject("invalid_modify_expr"))?;
                if expr.children.len() == 1 {
                    return Ok(dataviz_pbip_dax::unary_modifier(
                        function,
                        &expr.entity,
                        &body,
                    ));
                }
                let arg = expression_dax(&expr.children[1], work)?;
                if expr.children.len() == 3 {
                    let order = expression_dax(&expr.children[2], work)?;
                    return Ok(dataviz_pbip_dax::prior_in_partition(
                        &expr.entity,
                        &body,
                        &arg,
                        &order,
                    ));
                }
                return Ok(dataviz_pbip_dax::binary_modifier(
                    function,
                    &expr.entity,
                    &body,
                    &arg,
                ));
            }
            let mut filters = Vec::with_capacity(expr.children.len().saturating_sub(1));
            for child in &expr.children[1..] {
                filters.push(expression_dax(child, work)?);
            }
            if filters.is_empty() {
                Ok(body)
            } else {
                Ok(format!("CALCULATE({body}, {})", filters.join(", ")))
            }
        }
        "conditional" => {
            if expr.children.len() != 3 {
                return Err(VisualErr::Skip);
            }
            let cond = expression_dax(&expr.children[0], work)?;
            let true_expr = expression_dax(&expr.children[1], work)?;
            let false_expr = expression_dax(&expr.children[2], work)?;
            Ok(format!("IF({cond}, {true_expr}, {false_expr})"))
        }
        _ => Err(VisualErr::Skip),
    }
}

fn predicate_dax(
    pred: &Predicate,
    default_entity: &str,
    work: &mut Work,
) -> Result<String, VisualErr> {
    work.tick()?;
    let column = if pred.expression.kind == "field_ref"
        && pred.expression.entity.is_empty()
        && !default_entity.is_empty()
    {
        format!("{}[{}]", quote(default_entity), pred.expression.name)
    } else {
        expression_dax(&pred.expression, work)?
    };
    match pred.op.as_str() {
        "in" | "not_in" => {
            let values: Vec<String> = pred.values.iter().map(literal_dax).collect();
            let condition = format!("{column} IN {{{}}}", values.join(", "));
            if pred.op == "in" {
                Ok(condition)
            } else {
                Ok(format!("NOT {condition}"))
            }
        }
        "between" => {
            if pred.values.len() != 2 {
                return Err(VisualErr::Skip);
            }
            let low = literal_dax(&pred.values[0]);
            let high = literal_dax(&pred.values[1]);
            Ok(format!("{column} >= {low} && {column} <= {high}"))
        }
        "is_null" | "is_not_null" => {
            let condition = format!("ISBLANK({column})");
            if pred.op == "is_null" {
                Ok(condition)
            } else {
                Ok(format!("NOT {condition}"))
            }
        }
        "contains" | "not_contains" | "starts_with" | "ends_with" => {
            let Some(first) = pred.values.first() else {
                return Err(VisualErr::Reject("invalid_predicate_values"));
            };
            let needle = literal_dax(first);
            if pred.op == "starts_with" || pred.op == "ends_with" {
                let side = if pred.op == "starts_with" {
                    "LEFT"
                } else {
                    "RIGHT"
                };
                Ok(format!("{side}({column}, LEN({needle})) = {needle}"))
            } else {
                let condition = format!("CONTAINSSTRING({column}, {needle})");
                if pred.op == "not_contains" {
                    Ok(format!("NOT {condition}"))
                } else {
                    Ok(condition)
                }
            }
        }
        other => {
            let sym = predicate_symbol(other).ok_or(VisualErr::Skip)?;
            let Some(first) = pred.values.first() else {
                return Err(VisualErr::Reject("invalid_predicate_values"));
            };
            Ok(format!("{column} {sym} {}", literal_dax(first)))
        }
    }
}

fn grouping_columns(
    visual: &Visual,
    case_surrogates: &HashMap<(String, String), String>,
) -> Vec<String> {
    let mut columns = Vec::new();
    let mut seen = HashSet::new();
    let mut push_unique = |col: String| {
        if seen.insert(col.clone()) {
            columns.push(col);
        }
    };
    if let Some(query) = &visual.query {
        for expr in &query.group_by {
            if expr.kind == "field_ref" {
                let entity = if expr.entity.is_empty() {
                    query.from_datasource.as_str()
                } else {
                    expr.entity.as_str()
                };
                let field_name = case_surrogates
                    .get(&(entity.to_owned(), expr.name.clone()))
                    .map_or(expr.name.as_str(), String::as_str);
                let reference = if entity.is_empty() {
                    format!("[{field_name}]")
                } else {
                    format!("{}[{field_name}]", quote(entity))
                };
                push_unique(reference);
            }
        }
    }
    for (role, ref_val) in &visual.data_roles {
        if role == "value" {
            continue;
        }
        let Some(qualified) = ref_val.strip_prefix("entity:") else {
            continue;
        };
        if let Some((table, field)) = qualified.rsplit_once('.')
            && !table.is_empty()
            && !field.is_empty()
        {
            let resolved_field = case_surrogates
                .get(&(table.to_owned(), field.to_owned()))
                .map_or(field, String::as_str);
            push_unique(format!("{}[{resolved_field}]", quote(table)));
        }
    }
    columns
}

fn forecast_period_dax(column: &str, period: &str) -> Result<(String, String), VisualErr> {
    match period {
        "day" => Ok((column.to_owned(), format!("({column} + 1)"))),
        "week" => Ok((
            format!("({column} - WEEKDAY({column}, 2) + 1)"),
            "(__g0_start + 7)".to_owned(),
        )),
        "month" => Ok((
            format!("DATE(YEAR({column}), MONTH({column}), 1)"),
            "EDATE(__g0_start, 1)".to_owned(),
        )),
        "quarter" => Ok((
            format!("DATE(YEAR({column}), 1 + 3 * INT((MONTH({column}) - 1) / 3), 1)"),
            "EDATE(__g0_start, 3)".to_owned(),
        )),
        "year" => Ok((
            format!("DATE(YEAR({column}), 1, 1)"),
            "DATE(YEAR(__g0_start) + 1, 1, 1)".to_owned(),
        )),
        _ => Err(VisualErr::Skip),
    }
}

fn forecast_visual_dax(
    visual: &Visual,
    measure: &str,
    filters: &[String],
) -> Result<Option<String>, VisualErr> {
    let (Some(forecast), Some(query)) = (&visual.forecast, &visual.query) else {
        return Ok(None);
    };
    let Some(time_expr) = query
        .group_by
        .iter()
        .find(|expr| expr.kind == "field_ref" && expr.name == forecast.time_field)
    else {
        return Ok(None);
    };
    if query.group_by.len() != 1 {
        return Ok(None);
    }
    let entity = if time_expr.entity.is_empty() && !query.from_datasource.is_empty() {
        query.from_datasource.as_str()
    } else {
        time_expr.entity.as_str()
    };
    let column = field_ref_dax(entity, &time_expr.name);
    let (period_start, period_end) = forecast_period_dax(&column, &forecast.period)?;
    let base_entity = if entity.is_empty() {
        query.from_datasource.as_str()
    } else {
        entity
    };
    let base_table = quote(base_entity);
    let mut periods =
        format!("DISTINCT(SELECTCOLUMNS({base_table}, \"__g0_period\", {period_start}))");
    if !filters.is_empty() {
        periods = format!("CALCULATETABLE({periods}, {})", filters.join(", "));
    }
    let period_vars = if forecast.ignore_last != 0 {
        format!(
            "VAR __g0_all_periods = {periods} VAR __g0_periods = TOPN(MAX(0, COUNTROWS(__g0_all_periods) - {}), __g0_all_periods, [__g0_period], ASC)",
            forecast.ignore_last
        )
    } else {
        format!("VAR __g0_periods = {periods}")
    };
    let mut value_filters = filters.to_vec();
    value_filters.push(format!(
        "FILTER(ALL({column}), {column} >= __g0_start && {column} < {period_end})"
    ));
    let value_expression = format!("CALCULATE([{measure}], {})", value_filters.join(", "));
    Ok(Some(format!(
        "EVALUATE {period_vars} RETURN SELECTCOLUMNS(ADDCOLUMNS(__g0_periods, \"__g0_value\", VAR __g0_start = [__g0_period] RETURN {value_expression}), \"{}\", [__g0_period], \"value\", [__g0_value])",
        forecast.time_field
    )))
}

fn visual_dax(
    visual: &Visual,
    measure: &str,
    case_surrogates: &HashMap<(String, String), String>,
    work: &mut Work,
) -> Result<String, VisualErr> {
    let mut filters = Vec::new();
    if let Some(query) = &visual.query {
        filters.reserve(query.filters.len());
        for pred in &query.filters {
            filters.push(predicate_dax(pred, &query.from_datasource, work)?);
        }
    }
    if let Some(forecast_dax) = forecast_visual_dax(visual, measure, &filters)? {
        return Ok(forecast_dax);
    }
    let mut value_expression = format!("[{measure}]");
    if !filters.is_empty() {
        value_expression = format!("CALCULATE({value_expression}, {})", filters.join(", "));
    }
    let columns = grouping_columns(visual, case_surrogates);
    if !columns.is_empty() {
        let base_table = columns[0]
            .split_once('[')
            .map_or(columns[0].as_str(), |(head, _)| head);
        let grouping_table = if !filters.is_empty() {
            format!("CALCULATETABLE({base_table}, {})", filters.join(", "))
        } else {
            base_table.to_owned()
        };
        let column_list = columns.join(", ");
        let table_expression =
            format!("SUMMARIZE({grouping_table}, {column_list}, \"value\", {value_expression})");
        return Ok(format!("EVALUATE {table_expression}"));
    }
    Ok(format!("EVALUATE ROW(\"value\", {value_expression})"))
}

fn resolve_visual_measure(visual: &Visual, known_measures: &HashSet<String>) -> Option<String> {
    if let Some(reference) = visual
        .data_roles
        .iter()
        .find(|(k, _)| k == "value")
        .map(|(_, v)| v)
        && let Some(measure) = reference.strip_prefix("measure:")
        && known_measures.contains(measure)
    {
        return Some(measure.to_owned());
    }
    if let Some(query) = &visual.query {
        for expr in query.select.iter().flatten() {
            if expr.kind == "measure_ref" && known_measures.contains(&expr.name) {
                return Some(expr.name.clone());
            }
        }
    }
    None
}

pub fn generate_dax_queries(request: &Request, work: &mut Work) -> Res<Vec<VisualDaxQuery>> {
    let mut queries = Vec::new();
    for visual in &request.visuals {
        work.tick()?;
        let Some(measure) = resolve_visual_measure(visual, &request.known_measures) else {
            continue;
        };
        let dax = match visual_dax(visual, &measure, &request.case_surrogates, work) {
            Ok(dax) => dax,
            Err(VisualErr::Skip) => continue,
            Err(VisualErr::Reject(code)) => return Err(Fail::Reject(code)),
        };
        queries.push(VisualDaxQuery {
            visual_id: visual.name.clone(),
            measure,
            dax,
        });
    }
    Ok(queries)
}
