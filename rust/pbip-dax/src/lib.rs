pub mod tokens;

pub fn agg_to_dax_name(name: &str) -> Option<&'static str> {
    match name {
        "sum" => Some("SUM"),
        "avg" => Some("AVERAGE"),
        "count" => Some("COUNT"),
        "count_distinct" => Some("DISTINCTCOUNTNOBLANK"),
        "min" => Some("MIN"),
        "max" => Some("MAX"),
        "median" => Some("MEDIAN"),
        "stddev_samp" => Some("STDEV.S"),
        "stddev_pop" => Some("STDEV.P"),
        "var_samp" => Some("VAR.S"),
        "var_pop" => Some("VAR.P"),
        "percentile" => Some("PERCENTILE.INC"),
        _ => None,
    }
}

pub fn scalar_func_to_dax(name: &str) -> Option<&'static str> {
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
        "today" => Some("TODAY"),
        "now" => Some("NOW"),
        "power" => Some("POWER"),
        "sqrt" => Some("SQRT"),
        "exp" => Some("EXP"),
        "ln" => Some("LN"),
        "log10" => Some("LOG10"),
        "repeat" => Some("REPT"),
        _ => None,
    }
}

pub fn contains(text: &str, pattern: &str, nonempty_literal: bool) -> String {
    let search = format!("CONTAINSSTRINGEXACT({text}, {pattern})");
    if nonempty_literal {
        return search;
    }
    format!("IF(ISBLANK({text}) || ISBLANK({pattern}), FALSE(), LEN({pattern}) = 0 || {search})")
}

pub fn exact(left: &str, right: &str) -> String {
    format!("EXACT({left}, {right})")
}

pub fn one_of(text: &str, members: &[String]) -> String {
    let tests: Vec<String> = members.iter().map(|member| exact(text, member)).collect();
    format!("({})", tests.join(" || "))
}

pub fn starts_with(text: &str, prefix: &str) -> String {
    format!("EXACT(MID({text}, 1, LEN({prefix})), {prefix})")
}

pub fn ends_with(text: &str, suffix: &str) -> String {
    format!("EXACT(RIGHT({text}, LEN({suffix})), {suffix})")
}

pub fn strict_same(left: &str, right: &str) -> String {
    format!("({left} == {right})")
}

pub fn unless_blank(tested: &str, condition: &str) -> String {
    format!("IF(ISBLANK({tested}), BLANK(), {condition})")
}

pub fn include(iterator: &str, members: &str, body: &str) -> String {
    let result = format!("{iterator}({members}, CALCULATE({body}))");
    if iterator == "COUNTX" {
        format!("COALESCE({result}, 0)")
    } else {
        result
    }
}

pub fn identity_cast(name: &str, args: &[String]) -> Option<String> {
    match (name, args) {
        ("cast", [value]) => Some(value.clone()),
        _ => None,
    }
}

pub fn split_part(
    text: &str,
    delimiter: &str,
    index: i64,
    required: i64,
    depth: usize,
) -> Option<String> {
    if delimiter.is_empty()
        || delimiter.contains(['\n', '\r'])
        || index > 32
        || !(1..=32).contains(&required)
    {
        return None;
    }
    if index <= 0 {
        return Some("BLANK()".into());
    }
    let source = format!("__src{depth}");
    let sep = format!("__sep{depth}");
    let position = |n| format!("__pos{depth}_{n}");
    let mut vars = vec![
        format!("VAR {source} = {text}"),
        format!("VAR {sep} = \"{}\"", delimiter.replace('"', "\"\"")),
    ];
    for n in 1..=index.max(required - 1) {
        let start = if n == 1 {
            "1".into()
        } else {
            format!("{} + LEN({sep})", position(n - 1))
        };
        let find = format!("FIND({sep}, {source}, {start}, 0)");
        let value = if n == 1 {
            find
        } else {
            format!(
                "IF({} = 0 || {start} > LEN({source}), 0, {find})",
                position(n - 1)
            )
        };
        vars.push(format!("VAR {} = {value}", position(n)));
    }
    let from = if index == 1 {
        "1".into()
    } else {
        format!("{} + LEN({sep})", position(index - 1))
    };
    let end = position(index);
    let guard = if required.max(index) == 1 {
        format!("ISBLANK({source})")
    } else {
        format!(
            "ISBLANK({source}) || {} = 0",
            position(required.max(index) - 1)
        )
    };
    Some(format!(
        "({} RETURN IF({guard}, BLANK(), MID({source}, {from}, IF({end} = 0, LEN({source}) + 1, {end}) - ({from}))))",
        vars.join(" ")
    ))
}

pub fn regex_text(text: &str, pattern: &str, group: Option<i64>, depth: usize) -> Option<String> {
    for (delimiter, token) in [
        ("|", r"\|"),
        (".", r"\."),
        (",", ","),
        (":", ":"),
        (";", ";"),
        ("/", "/"),
        ("-", "-"),
        (" ", " "),
    ] {
        let class = format!("[^{token}]");
        let Some(group) = group else {
            if pattern == class {
                return Some(format!(
                    "(VAR __src{depth} = {text} RETURN IF(ISBLANK(__src{depth}), BLANK(), REPT(\"{delimiter}\", LEN(__src{depth}) - LEN(SUBSTITUTE(__src{depth}, \"{delimiter}\", \"\")))))"
                ));
            }
            continue;
        };
        let capture = format!("({class}*)");
        if !pattern.starts_with(&capture) {
            continue;
        }
        let mut candidate = capture.clone();
        for count in 1..=32 {
            if pattern == candidate && (1..=9).contains(&group) && group <= count {
                return split_part(text, delimiter, group, count, depth);
            }
            candidate.push_str(token);
            candidate.push_str(&capture);
        }
    }
    None
}

pub fn binary_op_to_dax(op: &str) -> Option<&'static str> {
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

pub fn binary(op: &str, left: &str, right: &str) -> Option<String> {
    let token = binary_op_to_dax(op)?;
    Some(if op == "div" {
        format!("DIVIDE({left}, {right})")
    } else {
        format!("({left} {token} {right})")
    })
}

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
        "AVERAGEX" | "SUMX" | "MINX" | "MAXX" if body.starts_with('[') => {
            format!("{function}(VALUES({argument}), {body})")
        }
        "AVERAGEX" | "SUMX" | "MINX" | "MAXX" => {
            format!("{function}(VALUES({argument}), CALCULATE({body}))")
        }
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
        && describe(column).0 == "field_ref"
    {
        match name {
            "in_scope" => return Some("ISINSCOPE"),
            "is_filtered" => return Some("ISFILTERED"),
            "is_cross_filtered" => return Some("ISCROSSFILTERED"),
            _ => {}
        }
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
