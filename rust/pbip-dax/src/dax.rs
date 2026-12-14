use crate::model::{
    Expr, Fail, MAX_EXPR_DEPTH, MAX_OUTPUT_BYTES, Request, Res, Scalar, assertion_error,
    py_repr_str, python_repr_f64, reject, value_error,
};
use std::collections::{HashMap, HashSet};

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
    let clean = if name.len() >= 2 && name.starts_with('[') && name.ends_with(']') {
        &name[1..name.len() - 1]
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

fn literal_to_dax(value: &Scalar) -> Res<String> {
    match value {
        Scalar::Null => Ok("BLANK()".to_owned()),
        Scalar::Bool(true) => Ok("TRUE".to_owned()),
        Scalar::Bool(false) => Ok("FALSE".to_owned()),
        Scalar::Int(s) => Ok(s.clone()),
        Scalar::Float(v) => Ok(python_repr_f64(*v)),
        Scalar::NonFinite(nf) => Ok(nf.as_str().to_owned()),
        Scalar::Str(s) => {
            let escaped = s.replace('"', "\"\"");
            Ok(format!("\"{escaped}\""))
        }
        other => {
            let text = other.py_str()?.replace('"', "\"\"");
            Ok(format!("\"{text}\""))
        }
    }
}

fn field_ref_to_dax(entity: &str, name: &str) -> String {
    if entity.is_empty() {
        bracket_column(name)
    } else {
        format!("{}{}", quote_table(entity), bracket_column(name))
    }
}

fn with_default_entity(expr: &Expr, entity: &str, depth: usize) -> Res<Expr> {
    if depth > MAX_EXPR_DEPTH {
        return reject("expr_depth_budget");
    }
    if entity.is_empty() {
        return Ok(expr.clone());
    }
    let mut children = Vec::with_capacity(expr.children.len());
    for child in &expr.children {
        children.push(with_default_entity(child, entity, depth + 1)?);
    }
    let mut resolved = expr.clone();
    resolved.children = children;
    if (resolved.kind == "field_ref" || resolved.kind == "agg" || resolved.kind == "window")
        && resolved.entity.is_empty()
    {
        resolved.entity = entity.to_owned();
    }
    Ok(resolved)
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
        "date_add" => Some("DATEADD"),
        "date_diff" => Some("DATEDIFF"),
        "today" => Some("TODAY"),
        "now" => Some("NOW"),
        "contains" => Some("CONTAINSSTRING"),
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

fn walk_entities<'a>(expr: &'a Expr, out: &mut HashSet<&'a str>, include_agg: bool) {
    if (expr.kind == "field_ref" || (include_agg && expr.kind == "agg")) && !expr.entity.is_empty()
    {
        out.insert(expr.entity.as_str());
    }
    for child in &expr.children {
        walk_entities(child, out, include_agg);
    }
}

struct Ctx<'a> {
    escapes: &'a HashMap<char, String>,
    notes: Vec<String>,
    notes_bytes: usize,
}

impl Ctx<'_> {
    fn push_note(&mut self, note: String) -> Res<()> {
        self.notes_bytes = self.notes_bytes.saturating_add(note.len());
        if self.notes_bytes > MAX_OUTPUT_BYTES {
            return reject("output_budget");
        }
        self.notes.push(note);
        Ok(())
    }
}

fn translate(expr: &Expr, ctx: &mut Ctx<'_>, depth: usize) -> Res<String> {
    if depth > MAX_EXPR_DEPTH {
        return reject("expr_depth_budget");
    }
    let out = match expr.kind.as_str() {
        "literal" => literal_to_dax(&expr.value)?,
        "opaque" => expr.value.py_str()?,
        "field_ref" => field_ref_to_dax(&expr.entity, &expr.name),
        "parameter_ref" | "measure_ref" => bracket_column(&expr.name),
        "principal" => "USERPRINCIPALNAME()".to_owned(),
        "unary" => {
            if expr.children.len() != 1 {
                return reject("invalid_unary_children");
            }
            let operand = translate(&expr.children[0], ctx, depth + 1)?;
            if expr.op == "neg" {
                format!("-{operand}")
            } else {
                format!("NOT {operand}")
            }
        }
        "binary" => {
            if expr.children.len() != 2 {
                return reject("invalid_binary_children");
            }
            let left_expr = &expr.children[0];
            let right_expr = &expr.children[1];
            let left_blank = left_expr.kind == "literal" && matches!(left_expr.value, Scalar::Null);
            let right_blank =
                right_expr.kind == "literal" && matches!(right_expr.value, Scalar::Null);
            if (expr.op == "eq" || expr.op == "ne") && (left_blank || right_blank) {
                let tested = if left_blank { right_expr } else { left_expr };
                let inner = translate(tested, ctx, depth + 1)?;
                let test = format!("ISBLANK({inner})");
                if expr.op == "eq" {
                    test
                } else {
                    format!("NOT {test}")
                }
            } else {
                let mut left = translate(left_expr, ctx, depth + 1)?;
                let mut right = translate(right_expr, ctx, depth + 1)?;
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
                        ctx.push_note(
                            "integer/string comparison coerced by formatting numeric left operand"
                                .to_owned(),
                        )?;
                    } else if right_num && left_expr.data_type == "string" {
                        let fmt = if right_expr.data_type == "integer" {
                            "0"
                        } else {
                            "0.################"
                        };
                        right = format!("FORMAT({right}, \"{fmt}\")");
                        ctx.push_note(
                            "integer/string comparison coerced by formatting numeric right operand"
                                .to_owned(),
                        )?;
                    }
                }
                let token = binary_op_to_dax(&expr.op).ok_or(Fail::Reject("invalid_binary_op"))?;
                format!("({left} {token} {right})")
            }
        }
        "func" => func_to_dax(expr, ctx, depth)?,
        "agg" => agg_to_dax(expr, ctx, depth)?,
        "modify" => modify_to_dax(expr, ctx, depth)?,
        "conditional" => {
            if expr.children.len() != 3 {
                return reject("invalid_conditional_children");
            }
            let condition = translate(&expr.children[0], ctx, depth + 1)?;
            let when_true = translate(&expr.children[1], ctx, depth + 1)?;
            let when_false = translate(&expr.children[2], ctx, depth + 1)?;
            format!("IF({condition}, {when_true}, {when_false})")
        }
        "lookup_map" => {
            let source = bracket_column(&expr.name);
            let entries = expr
                .value
                .mapping_entries()
                .ok_or(Fail::Reject("invalid_lookup_map_value"))?;
            let mut pairs = Vec::with_capacity(entries.len() * 2 + 1);
            for (key, value) in entries {
                pairs.push(literal_to_dax(key)?);
                pairs.push(literal_to_dax(value)?);
            }
            pairs.push(source.clone());
            format!("SWITCH({source}, {})", pairs.join(", "))
        }
        "set_membership" => {
            if let Some(members) = expr.value.sequence_items() {
                ctx.push_note(format!(
                    "initial set membership {} materialized; interactive mutation is not preserved",
                    py_repr_str(&expr.name, ctx.escapes)
                ))?;
                if members.is_empty() {
                    "BLANK()".to_owned()
                } else {
                    let mut values = Vec::with_capacity(members.len());
                    for member in members {
                        values.push(literal_to_dax(member)?);
                    }
                    format!(
                        "IF({} IN {{{}}}, TRUE(), BLANK())",
                        bracket_column(&expr.entity),
                        values.join(", ")
                    )
                }
            } else {
                ctx.push_note(format!(
                    "set din?mico {}: PBIP no conserva la selecci?n interactiva inicial",
                    py_repr_str(&expr.name, ctx.escapes)
                ))?;
                "FALSE()".to_owned()
            }
        }
        "window" => window_to_dax(expr, ctx, depth)?,
        "lod" => lod_to_dax(expr, ctx, depth)?,
        other => {
            return Err(assertion_error(format!(
                "expression kind no cubierto: {}",
                py_repr_str(other, ctx.escapes)
            )));
        }
    };
    if out.len() > MAX_OUTPUT_BYTES {
        return reject("output_budget");
    }
    Ok(out)
}

fn func_to_dax(expr: &Expr, ctx: &mut Ctx<'_>, depth: usize) -> Res<String> {
    let name = expr.name.as_str();
    let mut args = Vec::with_capacity(expr.children.len());
    for child in &expr.children {
        args.push(translate(child, ctx, depth + 1)?);
    }
    let dax_name = match scalar_func_to_dax(name) {
        Some(mapped) => mapped.to_owned(),
        None => {
            if name == "to_string" {
                let first = args.first().ok_or(Fail::Reject("invalid_func_children"))?;
                return Ok(format!("FORMAT({first}, \"\")"));
            }
            if name == "split" && args.len() == 3 {
                return Ok(format!(
                    "PATHITEM(SUBSTITUTE({}, {}, \"|\"), {}, TEXT)",
                    args[0], args[1], args[2]
                ));
            }
            if matches!(name, "regexp_extract" | "regexp_replace") {
                ctx.push_note(format!(
                    "{name} no tiene equivalente DAX nativo; se emite BLANK explícito"
                ))?;
                return Ok("BLANK()".to_owned());
            }
            ctx.push_note(format!(
                "función escalar sin equivalente DAX directo: {}",
                py_repr_str(name, ctx.escapes)
            ))?;
            dataviz_pycompat::py_upper(name)
        }
    };
    if name == "round" {
        if args.len() < 2 {
            args.push("0".to_owned());
            ctx.push_note("round sin decimales: se asume ROUND(x, 0)".to_owned())?;
        }
    } else if matches!(name, "floor" | "ceil") {
        if args.len() < 2 {
            args.push("1".to_owned());
            ctx.push_note(format!(
                "{name} sin significancia: se asume significancia 1"
            ))?;
        }
    } else if name == "cast" {
        ctx.push_note("cast aproximado: DAX no tiene operador cast genérico".to_owned())?;
    }
    Ok(format!("{dax_name}({})", args.join(", ")))
}

fn window_to_dax(expr: &Expr, ctx: &mut Ctx<'_>, depth: usize) -> Res<String> {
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
            if let Some(entries) = expr.value.dict_entries()
                && let Some((_, order_val)) = entries
                    .iter()
                    .find(|(k, _)| matches!(k, Scalar::Str(s) if s == "order_fields"))
                && let Some(order_fields) = order_val.sequence_items()
                && !order_fields.is_empty()
            {
                let mut fields = Vec::with_capacity(order_fields.len());
                for field in order_fields {
                    let text = field.py_str()?;
                    fields.push(format!("{selected_table}{}", bracket_column(&text)));
                }
                return Ok(format!(
                    "COUNTROWS(SUMMARIZE(ALLSELECTED({selected_table}), {}))",
                    fields.join(", ")
                ));
            }
            ctx.push_note("SIZE Tableau aproximado con COUNTROWS(ALLSELECTED(tabla))".to_owned())?;
            return Ok(format!("COUNTROWS(ALLSELECTED({selected_table}))"));
        }
        ctx.push_note("SIZE Tableau sin entidad de grano; se emite BLANK expl?cito".to_owned())?;
        return Ok("BLANK()".to_owned());
    }

    if expr.name == "lookup" && expr.children.len() >= 2 {
        let offset = &expr.children[1];
        if offset.kind == "literal" && offset.value.is_zero_literal() {
            return translate(&expr.children[0], ctx, depth + 1);
        }
    }

    if matches!(expr.name.as_str(), "min" | "max" | "sum") && !expr.children.is_empty() {
        let inner = translate(&expr.children[0], ctx, depth + 1)?;
        if selected_table.is_empty() {
            ctx.push_note(format!(
                "WINDOW_{} sin entidad de grano; se conserva la expresión interna",
                expr.name.to_uppercase()
            ))?;
            return Ok(inner);
        }
        ctx.push_note(format!(
            "WINDOW_{} aproximado sobre ALLSELECTED",
            expr.name.to_uppercase()
        ))?;
        if expr.name == "sum" {
            return Ok(format!("CALCULATE({inner}, ALLSELECTED({selected_table}))"));
        }
        return Ok(format!(
            "{}X(ALLSELECTED({selected_table}), CALCULATE({inner}))",
            expr.name.to_uppercase()
        ));
    }

    ctx.push_note(format!(
        "window {} sin equivalente DAX exacto",
        py_repr_str(&expr.name, ctx.escapes)
    ))?;
    Ok("BLANK()".to_owned())
}

fn lod_to_dax(expr: &Expr, ctx: &mut Ctx<'_>, depth: usize) -> Res<String> {
    if expr.children.is_empty() {
        return reject("invalid_lod_children");
    }
    let dimension_nodes = &expr.children[1..];
    if dimension_nodes
        .iter()
        .any(|child| child.kind != "field_ref")
    {
        ctx.push_note(format!(
            "LOD {} has a non-column dimension; emitted BLANK instead of dropping semantics",
            py_repr_str(&expr.name, ctx.escapes)
        ))?;
        return Ok("BLANK()".to_owned());
    }

    let body = translate(&expr.children[0], ctx, depth + 1)?;
    let mut dimensions = Vec::with_capacity(dimension_nodes.len());
    for child in dimension_nodes {
        dimensions.push(translate(child, ctx, depth + 1)?);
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
        ctx.push_note(
            "LOD 'fixed' con dimensiones sin una tabla ?nica; aproximaci?n expl?cita".to_owned(),
        )?;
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
        ctx.push_note("LOD 'include' has no exact PBIP grain mapping; emitted BLANK".to_owned())?;
        return Ok("BLANK()".to_owned());
    }
    ctx.push_note(format!(
        "LOD {} requiere contexto de grano PBIP; aproximaci?n expl?cita",
        py_repr_str(&expr.name, ctx.escapes)
    ))?;
    Ok(body)
}

fn agg_to_dax(expr: &Expr, ctx: &mut Ctx<'_>, depth: usize) -> Res<String> {
    if expr.children.is_empty() || expr.children.len() > 2 {
        return reject("invalid_agg_children");
    }
    let operand = &expr.children[0];
    let dax_name = agg_to_dax_name(&expr.name)
        .map(ToOwned::to_owned)
        .unwrap_or_else(|| dataviz_pycompat::py_upper(&expr.name));
    let inner = translate(operand, ctx, depth + 1)?;
    let filter_inner = if expr.children.len() == 2 {
        translate(&expr.children[1], ctx, depth + 1)?
    } else {
        String::new()
    };

    let core = if operand.kind == "set_membership" && expr.name == "count" {
        if expr.entity.is_empty() {
            return Err(value_error(
                "COUNT over set membership requires a grain entity",
            ));
        }
        if let Some(members) = operand.value.sequence_items() {
            ctx.push_note(format!(
                "COUNT over initial set membership {} materialized; interactive mutation is not preserved",
                py_repr_str(&operand.name, ctx.escapes)
            ))?;
            if members.is_empty() {
                "0".to_owned()
            } else {
                let table = quote_table(&expr.entity);
                let mut formatted = Vec::with_capacity(members.len());
                for member in members {
                    formatted.push(literal_to_dax(member)?);
                }
                let target = format!("{table}{}", bracket_column(&operand.entity));
                format!(
                    "COUNTROWS(FILTER({table}, {target} IN {{{}}}))",
                    formatted.join(", ")
                )
            }
        } else {
            ctx.push_note(
                "COUNT over dynamic set approximated with COUNTROWS; set selection is not preserved"
                    .to_owned(),
            )?;
            format!("COUNTROWS({})", quote_table(&expr.entity))
        }
    } else if operand.kind == "field_ref" {
        format!("{dax_name}({inner})")
    } else if matches!(
        operand.kind.as_str(),
        "measure_ref" | "agg" | "lod" | "window"
    ) {
        ctx.push_note(format!(
            "agregación {} exterior conservada como expresión ya agregada",
            py_repr_str(&expr.name, ctx.escapes)
        ))?;
        inner
    } else {
        let mut entities: HashSet<&str> = HashSet::new();
        walk_entities(operand, &mut entities, false);
        if entities.is_empty() && !expr.entity.is_empty() {
            entities.insert(expr.entity.as_str());
        }
        let iterator = match expr.name.as_str() {
            "sum" => Some("SUMX"),
            "avg" => Some("AVERAGEX"),
            "min" => Some("MINX"),
            "max" => Some("MAXX"),
            "median" => Some("MEDIANX"),
            "count" => Some("COUNTX"),
            _ => None,
        };
        if entities.len() != 1 || iterator.is_none() {
            return Err(value_error(format!(
                "agregación {} sobre expresión sin grano de entidad único",
                py_repr_str(&expr.name, ctx.escapes)
            )));
        }
        let iter_fn = iterator.unwrap_or_default();
        let entity_name = entities.into_iter().next().unwrap_or_default();
        format!("{iter_fn}({}, {inner})", quote_table(entity_name))
    };

    if filter_inner.is_empty() {
        Ok(core)
    } else {
        Ok(format!("CALCULATE({core}, {filter_inner})"))
    }
}

fn modify_to_dax(expr: &Expr, ctx: &mut Ctx<'_>, depth: usize) -> Res<String> {
    if expr.children.is_empty() {
        return Err(assertion_error("modify requiere un cuerpo"));
    }
    let body = translate(&expr.children[0], ctx, depth + 1)?;
    let mut filters = Vec::with_capacity(expr.children.len() - 1);
    for child in &expr.children[1..] {
        filters.push(translate(child, ctx, depth + 1)?);
    }
    if filters.is_empty() {
        Ok(body)
    } else {
        Ok(format!("CALCULATE({body}, {})", filters.join(", ")))
    }
}

pub fn expression_to_dax(request: &Request) -> Res<(String, Vec<String>)> {
    let resolved = with_default_entity(&request.expr, &request.default_entity, 1)?;
    let mut ctx = Ctx {
        escapes: &request.escapes,
        notes: Vec::new(),
        notes_bytes: 0,
    };
    let dax = translate(&resolved, &mut ctx, 1)?;
    Ok((dax, ctx.notes))
}
