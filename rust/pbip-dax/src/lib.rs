fn quote_table(name: &str) -> String {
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

pub fn prior_in_partition(entity: &str, body: &str, key: &str, order: &str) -> String {
    format!(
        "(VAR __key = SELECTEDVALUE({key}) VAR __rank = MIN({order}) RETURN CALCULATE({body}, FILTER(ALL({}), ISBLANK(__key) || {key} = __key && {order} < __rank)))",
        quote_table(entity)
    )
}

pub fn binary_modifier(function: &str, entity: &str, body: &str, argument: &str) -> String {
    match function {
        "FILTER" => format!(
            "CALCULATE({body}, FILTER({}, {argument}))",
            quote_table(entity)
        ),
        "REMOVEFILTERS" => format!("CALCULATE({body}, REMOVEFILTERS({argument}))"),
        "AVERAGEX" | "SUMX" | "MINX" | "MAXX" => format!("{function}(VALUES({argument}), {body})"),
        "ALL" | "ALLSELECTED" => format!(
            "CALCULATE({body}, FILTER({function}({}), {argument}))",
            quote_table(entity)
        ),
        _ => format!("{function}({body}, {argument})"),
    }
}

pub fn unary_modifier(function: &str, entity: &str, body: &str) -> String {
    if function == "REMOVEFILTERS" {
        return format!("CALCULATE({body}, REMOVEFILTERS({}))", quote_table(entity));
    }
    if function == "ALLSELECTED" {
        return format!("CALCULATE({body}, ALLSELECTED({}))", quote_table(entity));
    }
    if function == "AVERAGEX" {
        return format!("AVERAGEX({}, {body})", quote_table(entity));
    }
    format!("{function}({body})")
}

pub fn modifier<'a, T>(
    name: &str,
    entity: &str,
    children: &'a [T],
    describe: impl Fn(&'a T) -> (&'a str, &'a str, &'a [T]),
) -> Option<&'static str> {
    if !entity.is_empty() && name == "all_selected" && children.len() == 1 {
        return Some("ALLSELECTED");
    }
    if !entity.is_empty() && name == "remove_filter" && children.len() == 1 {
        return Some("REMOVEFILTERS");
    }
    if !entity.is_empty()
        && name == "prior_in_partition"
        && let [body, key, order] = children
        && describe(body).0 == "agg"
        && describe(key).0 == "field_ref"
        && describe(order).0 == "field_ref"
    {
        return Some("FILTER");
    }
    if let [metric] = children
        && name == "average_rows"
        && !entity.is_empty()
        && describe(metric).0 == "measure_ref"
    {
        return Some("AVERAGEX");
    }
    if let [column] = children
        && name == "in_scope"
        && describe(column).0 == "field_ref"
    {
        return Some("ISINSCOPE");
    }
    let [first, second] = children else {
        return None;
    };
    let (kind, op, args) = describe(second);
    match name {
        "year_to_date" if kind == "field_ref" => Some("TOTALYTD"),
        "selected_value" if describe(first).0 == "field_ref" => Some("SELECTEDVALUE"),
        "multiple_round" => Some("MROUND"),
        "remove_filter" if entity.is_empty() && kind == "field_ref" => Some("REMOVEFILTERS"),
        "reset_filter" if !entity.is_empty() && matches!(kind, "binary" | "unary" | "func") => {
            Some("ALL")
        }
        "selected_filter" if !entity.is_empty() && matches!(kind, "binary" | "unary" | "func") => {
            Some("ALLSELECTED")
        }
        "add_filter" if !entity.is_empty() && matches!(kind, "binary" | "unary" | "func") => {
            Some("FILTER")
        }
        "avg_values" if kind == "field_ref" => Some("AVERAGEX"),
        "sum_values" if kind == "field_ref" => Some("SUMX"),
        "min_values" if kind == "field_ref" => Some("MINX"),
        "max_values" if kind == "field_ref" => Some("MAXX"),
        "replace_filter" if matches!(kind, "unary" | "func") || matches!(op, "and" | "or") => {
            Some("CALCULATE")
        }
        "replace_filter"
            if kind == "binary"
                && matches!(op, "eq" | "ne" | "lt" | "le" | "gt" | "ge")
                && args.len() == 2
                && matches!(
                    (describe(&args[0]).0, describe(&args[1]).0),
                    ("field_ref", "literal") | ("literal", "field_ref")
                ) =>
        {
            Some("CALCULATE")
        }
        _ => None,
    }
}
