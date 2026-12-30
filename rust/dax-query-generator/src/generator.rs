use crate::model::{Expr, Fail, Predicate, Res, Scalar, Visual, Work, python_repr_f64};
use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};

pub struct VisualDaxQuery {
    pub visual_id: String,
    pub measure: String,
    pub dax: String,
}

#[derive(Debug)]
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

pub use dataviz_pbip_dax::quote_table as quote;
use dataviz_pbip_dax::{agg_to_dax_name as agg_dax, binary as binary_dax};

#[cfg(test)]
#[test]
fn contains_uses_literal_case_sensitive_search() {
    use std::time::{Duration, Instant};
    let mut work = Work::new(12, Instant::now() + Duration::from_secs(1));
    let mut node = Expr {
        kind: "field_ref".into(),
        name: "City".into(),
        entity: "O'Hare".into(),
        op: String::new(),
        value: Scalar::Null,
        children: vec![],
    };
    let field = node.clone();
    node.kind = "func".into();
    node.name = "contains".into();
    node.children = vec![field.clone(), field];
    assert!(
        expression_dax(&node, &mut work)
            .unwrap()
            .starts_with("IF(ISBLANK(")
    );
    node.children[1].kind = "literal".into();
    node.children[1].value = Scalar::Str("A*".into());
    assert_eq!(
        expression_dax(&node, &mut work).unwrap(),
        r#"CONTAINSSTRINGEXACT('O''Hare'[City], "A*")"#
    );
}

#[cfg(test)]
#[test]
fn filters_compare_text_and_blanks_like_the_export() {
    use crate::model::Predicate;
    use std::time::{Duration, Instant};
    let mut work = Work::new(10_000, Instant::now() + Duration::from_secs(1));
    let column = Expr {
        kind: "field_ref".into(),
        name: "x".into(),
        entity: "T".into(),
        op: String::new(),
        value: Scalar::Null,
        children: vec![],
    };
    let predicate = |op: &str, values: &[Scalar]| Predicate {
        op: op.to_owned(),
        expression: column.clone(),
        values: values.to_vec(),
    };
    let text = Scalar::Str("west".into());
    let cases = [
        (
            "in",
            vec![
                Scalar::Str("North".into()),
                Scalar::Str("South\"East".into()),
            ],
            r#"(EXACT('T'[x], "North") || EXACT('T'[x], "South""East"))"#,
        ),
        (
            "not_in",
            vec![Scalar::Str("North".into())],
            r#"NOT (EXACT('T'[x], "North"))"#,
        ),
        (
            "in",
            vec![Scalar::Int("1".into()), Scalar::Bool(true)],
            "'T'[x] IN {1, TRUE()}",
        ),
        (
            "between",
            vec![Scalar::Int("10".into()), Scalar::Float(99.5)],
            "('T'[x] >= 10) && IF(ISBLANK('T'[x]), BLANK(), ('T'[x] <= 99.5))",
        ),
        ("eq", vec![text.clone()], r#"EXACT('T'[x], "west")"#),
        ("ne", vec![text.clone()], r#"NOT EXACT('T'[x], "west")"#),
        ("eq", vec![Scalar::Str(String::new())], r#"('T'[x] == "")"#),
        ("eq", vec![Scalar::Int("0".into())], "('T'[x] == 0)"),
        ("ne", vec![Scalar::Int("0".into())], "NOT ('T'[x] == 0)"),
        ("eq", vec![Scalar::Int("5".into())], "('T'[x] = 5)"),
        ("ne", vec![Scalar::Int("5".into())], "('T'[x] <> 5)"),
        ("eq", vec![Scalar::Null], "ISBLANK('T'[x])"),
        ("ne", vec![Scalar::Null], "NOT ISBLANK('T'[x])"),
        (
            "lt",
            vec![Scalar::Int("100".into())],
            "IF(ISBLANK('T'[x]), BLANK(), ('T'[x] < 100))",
        ),
        ("gt", vec![Scalar::Int("100".into())], "('T'[x] > 100)"),
        (
            "lt",
            vec![Scalar::Bool(true)],
            "IF(ISBLANK('T'[x]), BLANK(), ('T'[x] < TRUE()))",
        ),
        (
            "gte",
            vec![Scalar::Int("-5".into())],
            "IF(ISBLANK('T'[x]), BLANK(), ('T'[x] >= -5))",
        ),
        ("lt", vec![Scalar::Int("-5".into())], "('T'[x] < -5)"),
        (
            "lte",
            vec![Scalar::Float(0.0)],
            "IF(ISBLANK('T'[x]), BLANK(), ('T'[x] <= 0.0))",
        ),
        ("is_null", vec![], "ISBLANK('T'[x])"),
        ("is_not_null", vec![], "NOT ISBLANK('T'[x])"),
        (
            "starts_with",
            vec![text.clone()],
            r#"EXACT(MID('T'[x], 1, LEN("west")), "west")"#,
        ),
        (
            "ends_with",
            vec![text.clone()],
            r#"EXACT(RIGHT('T'[x], LEN("west")), "west")"#,
        ),
        (
            "contains",
            vec![text],
            r#"CONTAINSSTRINGEXACT('T'[x], "west")"#,
        ),
        (
            "not_contains",
            vec![Scalar::Str(String::new())],
            r#"NOT IF(ISBLANK('T'[x]) || ISBLANK(""), FALSE(), LEN("") = 0 || CONTAINSSTRINGEXACT('T'[x], ""))"#,
        ),
    ];
    for (op, values, expected) in cases {
        let actual = predicate_dax(&predicate(op, &values), "", &mut work).unwrap();
        assert_eq!(actual, expected, "{op}");
    }
    let mut bare = predicate("eq", &[Scalar::Int("5".into())]);
    bare.expression.entity = String::new();
    assert_eq!(
        predicate_dax(&bare, "T", &mut work).unwrap(),
        "('T'[x] = 5)"
    );
    assert_eq!(predicate_dax(&bare, "", &mut work).unwrap(), "([x] = 5)");
    assert!(matches!(
        predicate_dax(&predicate("regex", &[]), "", &mut work),
        Err(VisualErr::Skip)
    ));
    assert!(matches!(
        predicate_dax(&predicate("eq", &[]), "", &mut work),
        Err(VisualErr::Reject("invalid_predicate_values"))
    ));
}

fn shared_op(op: &str) -> Option<&str> {
    match op {
        "eq" | "ne" | "lt" | "gt" => Some(op),
        "lte" => Some("le"),
        "gte" => Some("ge"),
        _ => None,
    }
}

fn func_dax(name: &str) -> Option<&'static str> {
    match name {
        "date_add" => Some("DATEADD"),
        "date_diff" => Some("DATEDIFF"),
        "contains" => Some("CONTAINSSTRING"),
        "to_string" => Some("FORMAT"),
        _ => dataviz_pbip_dax::scalar_func_to_dax(name),
    }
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
            binary_dax(&expr.op, &left, &right).ok_or(VisualErr::Skip)
        }
        "func" => {
            let mut args = Vec::with_capacity(expr.children.len());
            for child in &expr.children {
                args.push(expression_dax(child, work)?);
            }
            if let Some(value) = dataviz_pbip_dax::identity_cast(&expr.name, &args) {
                return Ok(value);
            }
            let name = func_dax(&expr.name).ok_or(VisualErr::Skip)?;
            if expr.name == "contains"
                && let [text, pattern] = args.as_slice()
            {
                let needle = &expr.children[1];
                return Ok(dataviz_pbip_dax::contains(
                    text,
                    pattern,
                    needle.kind == "literal"
                        && matches!(&needle.value, Scalar::Str(s) if !s.is_empty()),
                ));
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

fn can_be_blank(expr: &Expr) -> bool {
    expr.kind != "literal" || matches!(expr.value, Scalar::Null)
}

fn blank_against(scalar: &Scalar) -> Option<Ordering> {
    match scalar {
        Scalar::Null => Some(Ordering::Equal),
        Scalar::Bool(flag) => Some(false.cmp(flag)),
        Scalar::Int(raw) if raw == "0" => Some(Ordering::Equal),
        Scalar::Int(raw) => Some(if raw.starts_with('-') {
            Ordering::Greater
        } else {
            Ordering::Less
        }),
        Scalar::Float(number) => 0.0_f64.partial_cmp(number),
        Scalar::Str(text) => Some(0_usize.cmp(&text.len())),
        Scalar::NonFinite(_) => None,
    }
}

fn unless_blank(tested: &Expr, column: &str, plain: String, passes: bool) -> String {
    if can_be_blank(tested) && passes {
        dataviz_pbip_dax::unless_blank(column, &plain)
    } else {
        plain
    }
}

fn comparison(op: &str, column: &str, tested: &Expr, value: &Scalar) -> Result<String, VisualErr> {
    let shared = shared_op(op).ok_or(VisualErr::Skip)?;
    let literal = literal_dax(value);
    if matches!(op, "eq" | "ne") {
        let (same, negated) = if matches!(value, Scalar::Null) {
            (format!("ISBLANK({column})"), op == "ne")
        } else if let Scalar::Str(text) = value
            && !text.is_empty()
        {
            (dataviz_pbip_dax::exact(column, &literal), op == "ne")
        } else if can_be_blank(tested) && blank_against(value) == Some(Ordering::Equal) {
            (dataviz_pbip_dax::strict_same(column, &literal), op == "ne")
        } else {
            (
                dataviz_pbip_dax::binary(shared, column, &literal).ok_or(VisualErr::Skip)?,
                false,
            )
        };
        return Ok(if negated { format!("NOT {same}") } else { same });
    }
    let plain = dataviz_pbip_dax::binary(shared, column, &literal).ok_or(VisualErr::Skip)?;
    let blank_passes = matches!(
        (op, blank_against(value)),
        ("lt", Some(Ordering::Less))
            | ("lte", Some(Ordering::Less | Ordering::Equal))
            | ("gt", Some(Ordering::Greater))
            | ("gte", Some(Ordering::Greater | Ordering::Equal))
            | (_, None)
    );
    Ok(unless_blank(tested, column, plain, blank_passes))
}

fn predicate_dax(
    pred: &Predicate,
    default_entity: &str,
    work: &mut Work,
) -> Result<String, VisualErr> {
    work.tick()?;
    let mut tested = pred.expression.clone();
    if tested.kind == "field_ref" && tested.entity.is_empty() && !default_entity.is_empty() {
        tested.entity = default_entity.to_owned();
    }
    let column = expression_dax(&tested, work)?;
    match pred.op.as_str() {
        "in" | "not_in" => {
            let values: Vec<String> = pred.values.iter().map(literal_dax).collect();
            let listed = !values.is_empty()
                && pred
                    .values
                    .iter()
                    .all(|value| matches!(value, Scalar::Str(_)));
            let condition = if listed {
                dataviz_pbip_dax::one_of(&column, &values)
            } else {
                format!("{column} IN {{{}}}", values.join(", "))
            };
            Ok(if pred.op == "not_in" {
                format!("NOT {condition}")
            } else {
                condition
            })
        }
        "between" => {
            if pred.values.len() != 2 {
                return Err(VisualErr::Skip);
            }
            let low = comparison("gte", &column, &tested, &pred.values[0])?;
            let high = comparison("lte", &column, &tested, &pred.values[1])?;
            Ok(format!("{low} && {high}"))
        }
        "is_null" | "is_not_null" => {
            let condition = format!("ISBLANK({column})");
            Ok(if pred.op == "is_not_null" {
                format!("NOT {condition}")
            } else {
                condition
            })
        }
        "contains" | "not_contains" | "starts_with" | "ends_with" => {
            let Some(first) = pred.values.first() else {
                return Err(VisualErr::Reject("invalid_predicate_values"));
            };
            let needle = literal_dax(first);
            let condition = match pred.op.as_str() {
                "starts_with" => dataviz_pbip_dax::starts_with(&column, &needle),
                "ends_with" => dataviz_pbip_dax::ends_with(&column, &needle),
                _ => dataviz_pbip_dax::contains(
                    &column,
                    &needle,
                    matches!(first, Scalar::Str(s) if !s.is_empty()),
                ),
            };
            Ok(if pred.op == "not_contains" {
                format!("NOT {condition}")
            } else {
                condition
            })
        }
        other => {
            let Some(first) = pred.values.first() else {
                shared_op(other).ok_or(VisualErr::Skip)?;
                return Err(VisualErr::Reject("invalid_predicate_values"));
            };
            comparison(other, &column, &tested, first)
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
    let day = format!("DATE(YEAR({column}), MONTH({column}), DAY({column}))");
    match period {
        "day" => Ok((day, "(__g0_start + 1)".to_owned())),
        "week" => Ok((
            format!("({day} - WEEKDAY({column}, 2) + 1)"),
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

pub fn generate_dax_queries(
    visuals: &[Visual],
    known_measures: &HashSet<String>,
    case_surrogates: &HashMap<(String, String), String>,
    work: &mut Work,
) -> Res<Vec<VisualDaxQuery>> {
    let mut queries = Vec::new();
    for visual in visuals {
        work.tick()?;
        let Some(measure) = resolve_visual_measure(visual, known_measures) else {
            continue;
        };
        let dax = match visual_dax(visual, &measure, case_surrogates, work) {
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

#[cfg(test)]
mod tests {
    use super::forecast_period_dax;
    use crate::run;
    use serde_json::{Value, json};

    fn daily_forecast_request() -> Vec<u8> {
        serde_json::to_vec(&json!({
            "protocol": crate::PROTOCOL,
            "visuals": [{
                "name": "daily_trend",
                "data_roles": {
                    "value": "measure:total_amount",
                    "category": "entity:sales.order_date"
                },
                "forecast": {
                    "time_field": "order_date",
                    "period": "day",
                    "ignore_last": 0
                },
                "query": {
                    "from_datasource": "sales",
                    "select": [],
                    "group_by": [{
                        "kind": "field_ref",
                        "value": ["null", null],
                        "name": "order_date",
                        "entity": "",
                        "op": "",
                        "children": []
                    }],
                    "filters": []
                }
            }],
            "metrics": ["total_amount"],
            "case_surrogates": []
        }))
        .unwrap()
    }

    #[test]
    fn daily_forecast_bounds_end_relative_to_period_start() {
        let (start, end) = forecast_period_dax("'sales'[order_date]", "day").unwrap();
        assert_eq!(
            start,
            "DATE(YEAR('sales'[order_date]), MONTH('sales'[order_date]), DAY('sales'[order_date]))"
        );
        assert_eq!(end, "(__g0_start + 1)");
        let (start, end) = forecast_period_dax("'sales'[order_date]", "week").unwrap();
        assert_eq!(
            start,
            "(DATE(YEAR('sales'[order_date]), MONTH('sales'[order_date]), DAY('sales'[order_date])) - WEEKDAY('sales'[order_date], 2) + 1)"
        );
        assert_eq!(end, "(__g0_start + 7)");

        let response: Value = serde_json::from_slice(&run(&daily_forecast_request())).unwrap();
        assert_eq!(response["status"], "ok");
        assert_eq!(
            response["queries"][0]["dax"],
            "EVALUATE VAR __g0_periods = DISTINCT(SELECTCOLUMNS('sales', \"__g0_period\", DATE(YEAR('sales'[order_date]), MONTH('sales'[order_date]), DAY('sales'[order_date])))) RETURN SELECTCOLUMNS(ADDCOLUMNS(__g0_periods, \"__g0_value\", VAR __g0_start = [__g0_period] RETURN CALCULATE([total_amount], FILTER(ALL('sales'[order_date]), 'sales'[order_date] >= __g0_start && 'sales'[order_date] < (__g0_start + 1)))), \"order_date\", [__g0_period], \"value\", [__g0_value])"
        );
    }
}
