use crate::model::{
    ExportError, Expression, MAX_EXPR_DEPTH, decode_nonfinite_marker, format_number_python,
    py_repr_str, scalar_eq_python, validate_expression_tree,
};
use serde_json::Value;
use std::collections::HashSet;

pub fn quote_table(name: &str) -> String {
    let mut out = String::with_capacity(name.len() + 2);
    out.push('\'');
    for ch in name.chars() {
        if ch == '\'' {
            out.push_str("''");
        } else {
            out.push(ch);
        }
    }
    out.push('\'');
    out
}

pub fn bracket_column(name: &str) -> String {
    let clean = if name.starts_with('[') && name.ends_with(']') {
        if name.len() >= 2 {
            &name[1..name.len() - 1]
        } else {
            ""
        }
    } else {
        name
    };
    let mut out = String::with_capacity(clean.len() + 2);
    out.push('[');
    for ch in clean.chars() {
        if ch == ']' {
            out.push_str("]]");
        } else {
            out.push(ch);
        }
    }
    out.push(']');
    out
}

pub fn literal_to_dax(value: &Value) -> Result<String, ExportError> {
    if let Some(tag) = decode_nonfinite_marker(value) {
        return Ok(tag.to_string());
    }
    match value {
        Value::Null => Ok("BLANK()".to_string()),
        Value::Bool(true) => Ok("TRUE".to_string()),
        Value::Bool(false) => Ok("FALSE".to_string()),
        Value::Number(n) => format_number_python(n),
        Value::String(s) => {
            let escaped = s.replace('"', "\"\"");
            Ok(format!("\"{escaped}\""))
        }
        other => {
            let text = other.to_string().replace('"', "\"\"");
            Ok(format!("\"{text}\""))
        }
    }
}

fn moment_to_dax(value: &Value) -> Result<String, ExportError> {
    let parts: Option<Vec<u32>> = value.as_str().and_then(|text| {
        text.split(['-', ' ', ':'])
            .map(|part| part.parse().ok())
            .collect()
    });
    match parts.as_deref() {
        Some([year, month, day]) => Ok(format!("DATE({year}, {month}, {day})")),
        Some([year, month, day, hour, minute, second]) => Ok(format!(
            "(DATE({year}, {month}, {day}) + TIME({hour}, {minute}, {second}))"
        )),
        _ => Err(ExportError::value_error("invalid date literal")),
    }
}

fn field_ref_to_dax(entity: &str, name: &str) -> String {
    if !entity.is_empty() {
        format!("{}{}", quote_table(entity), bracket_column(name))
    } else {
        bracket_column(name)
    }
}

pub fn with_default_entity(expr: &Expression, entity: &str) -> Expression {
    if entity.is_empty() {
        return expr.clone();
    }
    let children: Vec<Expression> = expr
        .children
        .iter()
        .map(|c| with_default_entity(c, entity))
        .collect();
    let mut resolved = expr.clone();
    resolved.children = children;
    if (resolved.kind == "field_ref" || resolved.kind == "agg" || resolved.kind == "window")
        && resolved.entity.is_empty()
    {
        resolved.entity = entity.to_string();
    }
    resolved
}

pub fn expression_to_dax(
    expr: &Expression,
    default_entity: &str,
) -> Result<(String, Vec<String>), ExportError> {
    validate_expression_tree(expr)?;
    let resolved = with_default_entity(expr, default_entity);
    let mut notes = Vec::new();
    let dax = translate(&resolved, &mut notes, 0)?;
    Ok((dax, notes))
}

fn agg_to_dax_name(name: &str) -> Option<&'static str> {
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

fn scalar_func_to_dax(name: &str) -> Option<&'static str> {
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
        "hour" => Some("HOUR"),
        "minute" => Some("MINUTE"),
        "second" => Some("SECOND"),
        "date_add" => Some("DATEADD"),
        "date_diff" => Some("DATEDIFF"),
        "today" => Some("TODAY"),
        "now" => Some("NOW"),
        "contains" => Some("CONTAINSSTRINGEXACT"),
        _ => None,
    }
}

fn binary_op_to_dax(op: &str) -> Option<&'static str> {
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

fn walk_entities<'a>(expr: &'a Expression, out: &mut HashSet<&'a str>, include_agg: bool) {
    if ((expr.kind == "field_ref") || (include_agg && expr.kind == "agg"))
        && !expr.entity.is_empty()
    {
        out.insert(expr.entity.as_str());
    }
    for child in &expr.children {
        walk_entities(child, out, include_agg);
    }
}

fn translate(
    expr: &Expression,
    notes: &mut Vec<String>,
    depth: usize,
) -> Result<String, ExportError> {
    if depth > MAX_EXPR_DEPTH {
        return Err(ExportError::bounds("expression depth budget exceeded"));
    }
    match expr.kind.as_str() {
        "literal" if matches!(expr.data_type.as_str(), "date" | "timestamp") => {
            moment_to_dax(&expr.value)
        }
        "literal" => literal_to_dax(&expr.value),
        "opaque" => Ok(expr
            .value
            .as_str()
            .map(ToString::to_string)
            .unwrap_or_else(|| expr.value.to_string())),
        "field_ref" => Ok(field_ref_to_dax(&expr.entity, &expr.name)),
        "parameter_ref" | "measure_ref" => Ok(bracket_column(&expr.name)),
        "principal" => Ok("USERPRINCIPALNAME()".to_string()),
        "unary" => {
            let child = expr
                .children
                .first()
                .ok_or_else(|| ExportError::value_error("unary requires exactly one child"))?;
            let operand = translate(child, notes, depth + 1)?;
            if expr.op == "neg" && operand.starts_with('-') {
                Ok(format!("-({operand})"))
            } else if expr.op == "neg" {
                Ok(format!("-{operand}"))
            } else {
                Ok(format!("NOT {operand}"))
            }
        }
        "binary" => {
            if expr.children.len() != 2 {
                return Err(ExportError::value_error(
                    "binary requires exactly two children",
                ));
            }
            let left_expr = &expr.children[0];
            let right_expr = &expr.children[1];
            let left_blank = left_expr.kind == "literal" && left_expr.value.is_null();
            let right_blank = right_expr.kind == "literal" && right_expr.value.is_null();
            if (expr.op == "eq" || expr.op == "ne") && (left_blank || right_blank) {
                let tested = if left_blank { right_expr } else { left_expr };
                let inner = translate(tested, notes, depth + 1)?;
                let test = format!("ISBLANK({inner})");
                return Ok(if expr.op == "eq" {
                    test
                } else {
                    format!("NOT {test}")
                });
            }
            let mut left = translate(left_expr, notes, depth + 1)?;
            let mut right = translate(right_expr, notes, depth + 1)?;
            if matches!(expr.op.as_str(), "eq" | "ne" | "lt" | "le" | "gt" | "ge") {
                let left_num = matches!(left_expr.data_type.as_str(), "integer" | "decimal");
                let right_num = matches!(right_expr.data_type.as_str(), "integer" | "decimal");
                if left_num && right_expr.data_type == "string" {
                    let fmt = if left_expr.data_type == "integer" {
                        "0"
                    } else {
                        "0.################"
                    };
                    left = format!("FORMAT({left}, \"{fmt}\")");
                    notes.push(
                        "integer/string comparison coerced by formatting numeric left operand"
                            .to_string(),
                    );
                } else if right_num && left_expr.data_type == "string" {
                    let fmt = if right_expr.data_type == "integer" {
                        "0"
                    } else {
                        "0.################"
                    };
                    right = format!("FORMAT({right}, \"{fmt}\")");
                    notes.push(
                        "integer/string comparison coerced by formatting numeric right operand"
                            .to_string(),
                    );
                }
            }
            let token = binary_op_to_dax(&expr.op).ok_or_else(|| {
                ExportError::value_error(format!(
                    "binary op not allowed: {}",
                    py_repr_str(&expr.op)
                ))
            })?;
            Ok(format!("({left} {token} {right})"))
        }
        "func" => func_to_dax(expr, notes, depth),
        "agg" => agg_to_dax(expr, notes, depth),
        "modify" => modify_to_dax(expr, notes, depth),
        "conditional" => {
            if expr.children.len() != 3 {
                return Err(ExportError::value_error(
                    "conditional requires condition, true and false expressions",
                ));
            }
            let cond = translate(&expr.children[0], notes, depth + 1)?;
            let when_true = translate(&expr.children[1], notes, depth + 1)?;
            let when_false = translate(&expr.children[2], notes, depth + 1)?;
            Ok(format!("IF({cond}, {when_true}, {when_false})"))
        }
        "lookup_map" => {
            let source = bracket_column(&expr.name);
            let mut pairs = Vec::new();
            let obj = expr.value.as_object().ok_or_else(|| {
                ExportError::value_error(
                    "lookup_map requires a source field name and mapping value",
                )
            })?;
            if obj.len() == 1
                && let Some(Value::Array(entries)) = obj.get("__typed_entries__")
            {
                for entry in entries {
                    let Some(pair) = entry.as_array() else {
                        return Err(ExportError::invalid("invalid lookup_map typed entry"));
                    };
                    if pair.len() != 2 {
                        return Err(ExportError::invalid("invalid lookup_map typed pair"));
                    }
                    pairs.push(literal_to_dax(&pair[0])?);
                    pairs.push(literal_to_dax(&pair[1])?);
                }
            } else {
                for (key, value) in obj {
                    pairs.push(literal_to_dax(&Value::String(key.clone()))?);
                    pairs.push(literal_to_dax(value)?);
                }
            }
            pairs.push(source.clone());
            Ok(format!("SWITCH({source}, {})", pairs.join(", ")))
        }
        "set_membership" => {
            if let Value::Array(members) = &expr.value {
                notes.push(format!(
                    "initial set membership {} materialized; interactive mutation is not preserved",
                    py_repr_str(&expr.name)
                ));
                if members.is_empty() {
                    return Ok("BLANK()".to_string());
                }
                let mut formatted = Vec::with_capacity(members.len());
                for m in members {
                    formatted.push(literal_to_dax(m)?);
                }
                return Ok(format!(
                    "IF({} IN {{{}}}, TRUE(), BLANK())",
                    bracket_column(&expr.entity),
                    formatted.join(", ")
                ));
            }
            notes.push(format!(
                "set din?mico {}: PBIP no conserva la selecci?n interactiva inicial",
                py_repr_str(&expr.name)
            ));
            Ok("FALSE()".to_string())
        }
        "window" => window_to_dax(expr, notes, depth),
        "lod" => lod_to_dax(expr, notes, depth),
        other => Err(ExportError::invalid(format!(
            "expression kind no cubierto: {}",
            py_repr_str(other)
        ))),
    }
}

fn literal_count(expr: &Expression) -> Option<u64> {
    if expr.kind == "literal" {
        expr.value.as_u64()
    } else {
        None
    }
}

fn substring_to_dax(expr: &Expression, text: &str, start: &str, length: &str) -> String {
    if literal_count(&expr.children[2]).is_some() {
        if start == format!("(LEN({text}) - {length})") {
            return format!("RIGHT({text}, {length})");
        }
        if let Some(position) =
            literal_count(&expr.children[1]).and_then(|start| start.checked_add(1))
        {
            return format!("MID({text}, {position}, {length})");
        }
    }
    format!("MID({text}, MAX({start}, 0) + 1, MAX({length} + MIN({start}, 0), 0))")
}

fn contains_to_dax(expr: &Expression, text: &str, pattern: &str) -> String {
    let needle = &expr.children[1];
    let search = format!("CONTAINSSTRINGEXACT({text}, {pattern})");
    if needle.kind == "literal" && needle.value.as_str().is_some_and(|text| !text.is_empty()) {
        return search;
    }
    format!("IF(ISBLANK({text}) || ISBLANK({pattern}), FALSE(), LEN({pattern}) = 0 || {search})")
}

fn func_to_dax(
    expr: &Expression,
    notes: &mut Vec<String>,
    depth: usize,
) -> Result<String, ExportError> {
    let name = expr.name.as_str();
    let mut args = Vec::with_capacity(expr.children.len());
    for child in &expr.children {
        args.push(translate(child, notes, depth + 1)?);
    }
    if name == "date_trunc" {
        let (Some(date), Some(unit)) = (
            args.first(),
            expr.children.get(1).and_then(|unit| unit.value.as_str()),
        ) else {
            return Err(ExportError::value_error(
                "date_trunc requires a date and a literal unit",
            ));
        };
        return Ok(match unit {
            "year" => format!("DATE(YEAR({date}), 1, 1)"),
            "quarter" => format!("DATE(YEAR({date}), (QUARTER({date}) - 1) * 3 + 1, 1)"),
            "month" => format!("DATE(YEAR({date}), MONTH({date}), 1)"),
            "week_sunday" => format!("(INT({date}) - WEEKDAY({date}, 1) + 1)"),
            "week_monday" => format!("(INT({date}) - WEEKDAY({date}, 2) + 1)"),
            "day" => format!("DATE(YEAR({date}), MONTH({date}), DAY({date}))"),
            _ => {
                return Err(ExportError::value_error("date_trunc unit is not supported"));
            }
        });
    }
    match (name, args.as_slice()) {
        ("substring", [text, start, length]) => {
            return Ok(substring_to_dax(expr, text, start, length));
        }
        ("contains", [text, pattern]) => return Ok(contains_to_dax(expr, text, pattern)),
        _ => {}
    }
    let dax_name = match scalar_func_to_dax(name) {
        Some(mapped) => mapped.to_string(),
        None => {
            if name == "to_string" {
                let first = args.first().ok_or_else(|| {
                    ExportError::value_error("to_string requires at least one argument")
                })?;
                return Ok(format!("FORMAT({first}, \"\")"));
            }
            if name == "split" && args.len() == 3 {
                return Ok(format!(
                    "PATHITEM(SUBSTITUTE({}, {}, \"|\"), {}, TEXT)",
                    args[0], args[1], args[2]
                ));
            }
            if matches!(name, "regexp_extract" | "regexp_replace") {
                notes.push(format!(
                    "{name} no tiene equivalente DAX nativo; se emite BLANK explícito"
                ));
                return Ok("BLANK()".to_string());
            }
            notes.push(format!(
                "función escalar sin equivalente DAX directo: {}",
                py_repr_str(name)
            ));
            dataviz_pycompat::py_upper(name)
        }
    };
    if name == "round" {
        if args.len() < 2 {
            args.push("0".to_string());
            notes.push("round sin decimales: se asume ROUND(x, 0)".to_string());
        }
    } else if matches!(name, "floor" | "ceil") {
        if args.len() < 2 {
            args.push("1".to_string());
            notes.push(format!(
                "{name} sin significancia: se asume significancia 1"
            ));
        }
    } else if name == "cast" {
        notes.push("cast aproximado: DAX no tiene operador cast genérico".to_string());
    }
    Ok(format!("{dax_name}({})", args.join(", ")))
}

fn window_to_dax(
    expr: &Expression,
    notes: &mut Vec<String>,
    depth: usize,
) -> Result<String, ExportError> {
    let mut entities: HashSet<&str> = HashSet::new();
    walk_entities(expr, &mut entities, true);
    if !expr.entity.is_empty() {
        entities.insert(expr.entity.as_str());
    }
    let selected_table = if entities.len() == 1 {
        quote_table(entities.into_iter().next().unwrap_or_default())
    } else {
        String::new()
    };

    if expr.name == "size" {
        if !selected_table.is_empty() {
            if let Some(meta) = expr.value.as_object()
                && let Some(Value::Array(order_fields)) = meta.get("order_fields")
                && !order_fields.is_empty()
            {
                let mut fields = Vec::with_capacity(order_fields.len());
                for field in order_fields {
                    let text = match field {
                        Value::String(s) => s.clone(),
                        Value::Number(n) => format_number_python(n)?,
                        Value::Bool(b) => if *b { "True" } else { "False" }.to_string(),
                        Value::Null => "None".to_string(),
                        other => other.to_string(),
                    };
                    fields.push(format!("{selected_table}{}", bracket_column(&text)));
                }
                return Ok(format!(
                    "COUNTROWS(SUMMARIZE(ALLSELECTED({selected_table}), {}))",
                    fields.join(", ")
                ));
            }
            notes.push("SIZE Tableau aproximado con COUNTROWS(ALLSELECTED(tabla))".to_string());
            return Ok(format!("COUNTROWS(ALLSELECTED({selected_table}))"));
        }
        notes.push("SIZE Tableau sin entidad de grano; se emite BLANK expl?cito".to_string());
        return Ok("BLANK()".to_string());
    }

    if expr.name == "lookup" && expr.children.len() >= 2 {
        let offset = &expr.children[1];
        if offset.kind == "literal" && scalar_eq_python(&offset.value, &Value::Number(0.into())) {
            return translate(&expr.children[0], notes, depth + 1);
        }
    }

    if matches!(expr.name.as_str(), "min" | "max" | "sum") && !expr.children.is_empty() {
        let inner = translate(&expr.children[0], notes, depth + 1)?;
        if selected_table.is_empty() {
            notes.push(format!(
                "WINDOW_{} sin entidad de grano; se conserva la expresión interna",
                expr.name.to_uppercase()
            ));
            return Ok(inner);
        }
        notes.push(format!(
            "WINDOW_{} aproximado sobre ALLSELECTED",
            expr.name.to_uppercase()
        ));
        if expr.name == "sum" {
            return Ok(format!("CALCULATE({inner}, ALLSELECTED({selected_table}))"));
        }
        return Ok(format!(
            "{}X(ALLSELECTED({selected_table}), CALCULATE({inner}))",
            expr.name.to_uppercase()
        ));
    }

    notes.push(format!(
        "window {} sin equivalente DAX exacto",
        py_repr_str(&expr.name)
    ));
    Ok("BLANK()".to_string())
}

fn lod_to_dax(
    expr: &Expression,
    notes: &mut Vec<String>,
    depth: usize,
) -> Result<String, ExportError> {
    let dimension_nodes = &expr.children[1..];
    if dimension_nodes
        .iter()
        .any(|child| child.kind != "field_ref")
    {
        notes.push(format!(
            "LOD {} has a non-column dimension; emitted BLANK instead of dropping semantics",
            py_repr_str(&expr.name)
        ));
        return Ok("BLANK()".to_string());
    }

    let body = translate(&expr.children[0], notes, depth + 1)?;
    let mut dimensions = Vec::with_capacity(dimension_nodes.len());
    for child in dimension_nodes {
        dimensions.push(translate(child, notes, depth + 1)?);
    }

    if expr.name == "fixed" {
        if dimensions.is_empty() {
            return Ok(format!("CALCULATE({body}, REMOVEFILTERS())"));
        }
        let mut entities: HashSet<&str> = HashSet::new();
        for child in dimension_nodes {
            if !child.entity.is_empty() {
                entities.insert(child.entity.as_str());
            }
        }
        if entities.len() == 1 {
            let table = quote_table(entities.into_iter().next().unwrap_or_default());
            return Ok(format!(
                "CALCULATE({body}, ALLEXCEPT({table}, {}))",
                dimensions.join(", ")
            ));
        }
        notes.push(
            "LOD 'fixed' con dimensiones sin una tabla ?nica; aproximaci?n expl?cita".to_string(),
        );
        return Ok(body);
    }
    if expr.name == "exclude" && !dimensions.is_empty() {
        let filters: Vec<String> = dimensions
            .iter()
            .map(|d| format!("REMOVEFILTERS({d})"))
            .collect();
        return Ok(format!("CALCULATE({body}, {})", filters.join(", ")));
    }
    if expr.name == "include" && !dimensions.is_empty() {
        notes.push("LOD 'include' has no exact PBIP grain mapping; emitted BLANK".to_string());
        return Ok("BLANK()".to_string());
    }
    notes.push(format!(
        "LOD {} requiere contexto de grano PBIP; aproximaci?n expl?cita",
        py_repr_str(&expr.name)
    ));
    Ok(body)
}

fn iterator(aggregate: &str) -> Option<&'static str> {
    match aggregate {
        "sum" => Some("SUMX"),
        "avg" => Some("AVERAGEX"),
        "min" => Some("MINX"),
        "max" => Some("MAXX"),
        "median" => Some("MEDIANX"),
        "count" => Some("COUNTX"),
        _ => None,
    }
}

fn fixed_members(
    operand: &Expression,
    notes: &mut Vec<String>,
    depth: usize,
) -> Result<Option<String>, ExportError> {
    if operand.kind != "lod" || operand.name != "fixed" {
        return Ok(None);
    }
    let dimensions = &operand.children[1..];
    let entity = dimensions.first().map_or("", |first| first.entity.as_str());
    let is_single_table = !entity.is_empty()
        && dimensions
            .iter()
            .all(|dimension| dimension.kind == "field_ref" && dimension.entity == entity);
    if !is_single_table {
        return Ok(None);
    }
    let columns = dimensions
        .iter()
        .map(|dimension| translate(dimension, notes, depth + 1))
        .collect::<Result<Vec<_>, _>>()?;
    Ok(Some(format!(
        "SUMMARIZE({}, {})",
        quote_table(entity),
        columns.join(", ")
    )))
}

fn agg_to_dax(
    expr: &Expression,
    notes: &mut Vec<String>,
    depth: usize,
) -> Result<String, ExportError> {
    let operand = &expr.children[0];
    let dax_name = agg_to_dax_name(&expr.name)
        .map(ToString::to_string)
        .unwrap_or_else(|| dataviz_pycompat::py_upper(&expr.name));
    let inner = translate(operand, notes, depth + 1)?;
    let filter_inner = if expr.children.len() == 2 {
        translate(&expr.children[1], notes, depth + 1)?
    } else {
        String::new()
    };

    let core = if let Some(iter_fn) = iterator(&expr.name)
        && let Some(members) = fixed_members(operand, notes, depth)?
    {
        format!("{iter_fn}({members}, {inner})")
    } else if operand.kind == "set_membership" && expr.name == "count" {
        if expr.entity.is_empty() {
            return Err(ExportError::value_error(
                "COUNT over set membership requires a grain entity",
            ));
        }
        if let Value::Array(members) = &operand.value {
            notes.push(format!(
                "COUNT over initial set membership {} materialized; interactive mutation is not preserved",
                py_repr_str(&operand.name)
            ));
            if members.is_empty() {
                "0".to_string()
            } else {
                let table = quote_table(&expr.entity);
                let mut formatted = Vec::with_capacity(members.len());
                for m in members {
                    formatted.push(literal_to_dax(m)?);
                }
                let target = format!("{table}{}", bracket_column(&operand.entity));
                format!(
                    "COUNTROWS(FILTER({table}, {target} IN {{{}}}))",
                    formatted.join(", ")
                )
            }
        } else {
            notes.push(
                "COUNT over dynamic set approximated with COUNTROWS; set selection is not preserved"
                    .to_string(),
            );
            format!("COUNTROWS({})", quote_table(&expr.entity))
        }
    } else if operand.kind == "field_ref" {
        format!("{dax_name}({inner})")
    } else if matches!(
        operand.kind.as_str(),
        "measure_ref" | "agg" | "lod" | "window"
    ) {
        notes.push(format!(
            "agregación {} exterior conservada como expresión ya agregada",
            py_repr_str(&expr.name)
        ));
        inner
    } else {
        let mut entities: HashSet<&str> = HashSet::new();
        walk_entities(operand, &mut entities, false);
        if entities.is_empty() && !expr.entity.is_empty() {
            entities.insert(expr.entity.as_str());
        }
        let iterator = iterator(&expr.name);
        if entities.len() != 1 || iterator.is_none() {
            return Err(ExportError::value_error(format!(
                "agregación {} sobre expresión sin grano de entidad único",
                py_repr_str(&expr.name)
            )));
        }
        let iter_fn = iterator.unwrap_or_default();
        let entity_name = entities.into_iter().next().unwrap_or_default();
        format!("{iter_fn}({}, {inner})", quote_table(entity_name))
    };

    if !filter_inner.is_empty() {
        Ok(format!("CALCULATE({core}, {filter_inner})"))
    } else {
        Ok(core)
    }
}

fn modify_to_dax(
    expr: &Expression,
    notes: &mut Vec<String>,
    depth: usize,
) -> Result<String, ExportError> {
    if !expr.name.is_empty() {
        let function = dataviz_pbip_dax::modifier(&expr.name, &expr.entity, &expr.children, |e| {
            (&e.kind, &e.op, &e.children)
        })
        .ok_or_else(|| {
            ExportError::value_error(format!("unsupported named modify in DAX: {}", expr.name))
        })?;
        let body = translate(&expr.children[0], notes, depth + 1)?;
        if expr.children.len() == 1 {
            return Ok(dataviz_pbip_dax::unary_modifier(
                function,
                &expr.entity,
                &body,
            ));
        }
        let arg = translate(&expr.children[1], notes, depth + 1)?;
        if expr.children.len() == 3 {
            let order = translate(&expr.children[2], notes, depth + 1)?;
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
    if expr.children.is_empty() {
        return Err(ExportError::invalid("modify requiere un cuerpo"));
    }
    let body = translate(&expr.children[0], notes, depth + 1)?;
    let mut filters = Vec::with_capacity(expr.children.len() - 1);
    for child in &expr.children[1..] {
        filters.push(translate(child, notes, depth + 1)?);
    }
    if filters.is_empty() {
        Ok(body)
    } else {
        Ok(format!("CALCULATE({body}, {})", filters.join(", ")))
    }
}
