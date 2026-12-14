use crate::model::{Fail, MAX_INT_DIGITS, Res, Work, reject};
use crate::pyre::{I, Regex, S};
use crate::text::{
    chars, float_repr, int_repr, keyword_lower, keyword_upper, repr, slice, string, strip,
    strip_chars, strip_comments, upper_equals,
};
use std::sync::LazyLock;

pub const AGGREGATIONS: [(&str, &str); 7] = [
    ("SUM", "sum()"),
    ("AVG", "mean()"),
    ("COUNT", "count()"),
    ("COUNTD", "nunique(dropna=True)"),
    ("MIN", "min()"),
    ("MAX", "max()"),
    ("MEDIAN", "median()"),
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    Candidate(String),
    Unsupported(String),
}

fn compile(pattern: &str, flags: u8) -> Regex {
    match Regex::new(pattern, flags) {
        Ok(regex) => regex,
        Err(reason) => panic!("invalid static pattern {pattern}: {reason}"),
    }
}

macro_rules! pattern {
    ($name:ident, $source:expr, $flags:expr) => {
        static $name: LazyLock<Regex> = LazyLock::new(|| compile($source, $flags));
    };
}

pattern!(COLUMN, r"\[([^\]]+)\]", 0);
pattern!(IF_START, r"^IF\s*", I);
pattern!(IF_TOKENS, r"\b(IF|THEN|ELSEIF|ELSE|END)\b", I);
pattern!(CASE_HEADER, r"^CASE\s+(.+?)\s+WHEN\s+", I | S);
pattern!(WHEN_WORD, r"WHEN\b", I);
pattern!(WHEN_BRANCH, r"WHEN\s+(.+?)\s+THEN\s+", I | S);
pattern!(CASE_TOKENS, r"\b(IF|END|WHEN|ELSE)\b", I);
pattern!(FINAL_END, r"\bEND\s*$", I);
pattern!(
    REGEXP_LEVEL,
    r#"LEN\s*\(\s*REGEXP_REPLACE\s*\(\s*\[Parameters\]\.\[([^\]]+)\]\s*,\s*(['"])\[\^\\\|\]\2\s*,\s*(['"])\3\s*\)\s*\)\s*\+\s*1"#,
    I | S
);
pattern!(LOOKUP_ZERO, r"LOOKUP\s*\(\s*(.+)\s*,\s*0\s*\)", I | S);
pattern!(
    HAS_AGGREGATE,
    r"\b(?:SUM|AVG|MIN|MAX|COUNTD|COUNT|MEDIAN|WINDOW_MIN|WINDOW_MAX)\s*\(",
    I
);
pattern!(
    DATE_HEADER,
    r#"['"]Datos hasta\s+['"].*?MAX\s*\(\s*\[([^\]]+)\]\s*\)"#,
    I | S
);
pattern!(DATEPART_DAY, r#"DATEPART\s*\(\s*['"]day['"]"#, I);
pattern!(DATEPART_MONTH, r#"DATEPART\s*\(\s*['"]month['"]"#, I);
pattern!(DATEPART_YEAR, r#"DATEPART\s*\(\s*['"]year['"]"#, I);
pattern!(CASE_INDEX, r"CASE\s+INDEX\s*\(\s*\)(.*?)END", I | S);
pattern!(
    CASE_INDEX_BRANCH,
    r#"WHEN\s+(-?\d+)\s+THEN\s+(['"])(.*?)\2"#,
    I | S
);
pattern!(INDEX_CALL, r"INDEX\s*\(\s*\)", I);
pattern!(
    LOD,
    r"\{\s*(FIXED|INCLUDE|EXCLUDE)(?:\s+(.+?))?\s*:\s*(SUM|AVG|MIN|MAX|COUNT|COUNTD)\s*\(\s*\[([^\]]+)\]\s*\)\s*\}",
    I | S
);
pattern!(
    PARAMETER,
    r#"PARAMETER\(\s*(['"])(.*?)\1\s*,\s*(.*?)\s*\)"#,
    I | S
);
pattern!(
    PARAMETER_COMPARISON,
    r"\s*(?:\[Parameters\]\.\[[^\]]+\]|STR\s*\(\s*\[[^\]]+\]\s*\)|\[[^\]]+\])\s*(?:<>|!=|<=|>=|=|<|>)\s*(?:\[Parameters\]\.\[[^\]]+\]|STR\s*\(\s*\[[^\]]+\]\s*\)|\[[^\]]+\])\s*",
    I | S
);
pattern!(
    CASE_PARAMETER,
    r"CASE\s+\[Parameters\]\.\[([^\]]+)\](.*?)END",
    I | S
);
pattern!(
    CASE_PARAMETER_BRANCH,
    r"WHEN\s+([^\s]+)\s+THEN\s+\[([^\]]+)\]",
    I
);
pattern!(NUMBER, r"-?\d+(?:\.\d+)?", 0);
pattern!(CASE_START, r"^CASE\b", I);
pattern!(
    WINDOW_EXTREME,
    r"WINDOW_(?:MIN|MAX)\s*\(\s*((?:SUM|AVG|MIN|MAX|COUNTD|COUNT)\s*\(\s*\[[^\]]+\]\s*\))\s*\)",
    I
);
pattern!(AGG_SUM, r"\bSUM\s*\(\s*\[([^\]]+)\]\s*\)", I);
pattern!(AGG_AVG, r"\bAVG\s*\(\s*\[([^\]]+)\]\s*\)", I);
pattern!(AGG_COUNT, r"\bCOUNT\s*\(\s*\[([^\]]+)\]\s*\)", I);
pattern!(AGG_COUNTD, r"\bCOUNTD\s*\(\s*\[([^\]]+)\]\s*\)", I);
pattern!(AGG_MIN, r"\bMIN\s*\(\s*\[([^\]]+)\]\s*\)", I);
pattern!(AGG_MAX, r"\bMAX\s*\(\s*\[([^\]]+)\]\s*\)", I);
pattern!(AGG_MEDIAN, r"\bMEDIAN\s*\(\s*\[([^\]]+)\]\s*\)", I);
pattern!(AVG_NUMBER, r"\bAVG\s*\(\s*(-?\d+(?:\.\d+)?)\s*\)", I);
pattern!(
    IF_ELSE,
    r"IF\s+(.*?)\s+THEN\s+(.*?)\s+ELSE\s+(.*?)\s+END",
    I | S
);
pattern!(EQUALS, r"(?<![<>=!])=(?!=)", 0);
pattern!(NULL_WORD, r"\bNULL\b", I);
pattern!(TRUE_WORD, r"\bTRUE\b", I);
pattern!(FALSE_WORD, r"\bFALSE\b", I);
pattern!(UNTRANSLATED, r"\[(?!df\.get\()[^\]]+\]", 0);
pattern!(CALCULATION, r"\[(Calculation_[^\]]+)\]", 0);

pub fn parameter_pattern() -> &'static Regex {
    &PARAMETER
}

fn literal(text: &str) -> Vec<char> {
    chars(text)
}

fn translate_value(expression: &[char], work: &mut Work) -> Res<Vec<char>> {
    let stripped = strip_comments(expression);
    let value = strip(&stripped);
    if let Some(nested) = translate_if(value, work)? {
        return Ok(nested);
    }
    if value.is_empty() || upper_equals(value, "NULL") {
        return Ok(literal("None"));
    }
    if let Some(found) = COLUMN.fullmatch(value, work)? {
        return Ok(chars(&format!("df.get({})", repr(found.text(value, 1)))));
    }
    Ok(value.to_vec())
}

fn translate_if(expression: &[char], work: &mut Work) -> Res<Option<Vec<char>>> {
    work.enter()?;
    let result = translate_if_inner(expression, work);
    work.leave();
    result
}

fn tableau_if(condition: &[char], when_true: &[char], when_false: &[char]) -> Vec<char> {
    let mut out = chars(&format!("_tableau_if(df, {}, ", repr(condition)));
    out.extend_from_slice(when_true);
    out.extend(", ".chars());
    out.extend_from_slice(when_false);
    out.extend(", parameters)".chars());
    out
}

fn translate_if_inner(expression: &[char], work: &mut Work) -> Res<Option<Vec<char>>> {
    let stripped = strip_comments(expression);
    let source = strip(&stripped);
    if IF_START.prefix(source, work)?.is_none() {
        return Ok(None);
    }
    let tokens = IF_TOKENS.find_all(source, work)?;
    let Some(first) = tokens.first() else {
        return Ok(None);
    };
    if keyword_upper(first.text(source, 1)) != "IF" {
        return Ok(None);
    }
    let mut depth = 1usize;
    let mut then_token = None;
    let mut boundary = None;
    let mut closing = None;
    for (position, token) in tokens.iter().enumerate().skip(1) {
        let keyword = keyword_upper(token.text(source, 1));
        if keyword == "IF" {
            depth += 1;
        } else if keyword == "END" {
            depth -= 1;
            if depth == 0 {
                closing = Some(position);
                break;
            }
        } else if keyword == "THEN" && depth == 1 && then_token.is_none() {
            then_token = Some(position);
        } else if (keyword == "ELSEIF" || keyword == "ELSE") && depth == 1 && then_token.is_some() {
            boundary = Some(position);
            break;
        }
    }
    let Some(then_index) = then_token else {
        return Ok(None);
    };
    let then = &tokens[then_index];
    let condition = strip(&source[first.end..then.start]);
    let Some(boundary_index) = boundary else {
        let Some(closing_index) = closing else {
            return Ok(None);
        };
        let when_true = strip(&source[then.end..tokens[closing_index].start]);
        let value = translate_value(when_true, work)?;
        return Ok(Some(tableau_if(condition, &value, &literal("None"))));
    };
    let edge = &tokens[boundary_index];
    let when_true = strip(&source[then.end..edge.start]);
    let when_false = if keyword_upper(edge.text(source, 1)) == "ELSEIF" {
        let mut nested = literal("IF ");
        nested.extend_from_slice(&source[edge.end..]);
        match translate_if(&nested, work)? {
            Some(value) => value,
            None => return Ok(None),
        }
    } else {
        let mut depth = 1i64;
        let mut final_close = None;
        for token in &tokens[boundary_index + 1..] {
            let keyword = keyword_upper(token.text(source, 1));
            depth += i64::from(keyword == "IF");
            depth -= i64::from(keyword == "END");
            if depth == 0 {
                final_close = Some(token);
                break;
            }
        }
        let Some(final_close) = final_close else {
            return Ok(None);
        };
        translate_value(&source[edge.end..final_close.start], work)?
    };
    let value = translate_value(when_true, work)?;
    Ok(Some(tableau_if(condition, &value, &when_false)))
}

fn translate_case(expression: &[char], work: &mut Work) -> Res<Option<Vec<char>>> {
    let stripped = strip_comments(expression);
    let source = strip(&stripped);
    let Some(header) = CASE_HEADER.prefix(source, work)? else {
        return Ok(None);
    };
    let selector = strip(header.text(source, 1)).to_vec();
    let whole = header.text(source, 0);
    let marker = ['W', 'H', 'E', 'N'];
    let tail_len = whole
        .windows(4)
        .rposition(|window| window == marker)
        .map_or(whole.len(), |index| whole.len() - index - 4);
    let mut cursor = header.end as i64 - tail_len as i64 - 4;
    let mut branches: Vec<(Vec<char>, Vec<char>)> = Vec::new();
    let mut fallback = literal("None");
    while WHEN_WORD
        .prefix(slice(source, cursor, None), work)?
        .is_some()
    {
        let rest = slice(source, cursor, None);
        let Some(when_match) = WHEN_BRANCH.prefix(rest, work)? else {
            return Ok(None);
        };
        let branch_key = strip(when_match.text(rest, 1)).to_vec();
        let value_start = cursor + when_match.end as i64;
        let tail = slice(source, value_start, None);
        let mut depth = 0usize;
        let mut boundary = None;
        for token in CASE_TOKENS.find_all(tail, work)? {
            let keyword = keyword_upper(token.text(tail, 1));
            if keyword == "IF" {
                depth += 1;
            } else if keyword == "END" {
                if depth > 0 {
                    depth -= 1;
                } else {
                    boundary = Some(token);
                    break;
                }
            } else if (keyword == "WHEN" || keyword == "ELSE") && depth == 0 {
                boundary = Some(token);
                break;
            }
        }
        let Some(boundary) = boundary else {
            return Ok(None);
        };
        let value_end = value_start + boundary.start as i64;
        branches.push((
            branch_key,
            strip(slice(source, value_start, Some(value_end))).to_vec(),
        ));
        cursor = value_start + boundary.start as i64;
        let keyword = keyword_upper(boundary.text(tail, 1));
        if keyword == "ELSE" {
            let remainder = slice(source, cursor, None);
            let Some(final_end) = FINAL_END.search(remainder, work)? else {
                return Ok(None);
            };
            fallback = translate_value(
                slice(
                    source,
                    cursor + boundary.end as i64,
                    Some(cursor + final_end.start as i64),
                ),
                work,
            )?;
            break;
        }
        if keyword == "END" {
            break;
        }
    }
    if branches.is_empty() {
        return Ok(None);
    }
    let mut translated = fallback;
    for (branch_key, branch_value) in branches.iter().rev() {
        let mut condition = selector.clone();
        condition.extend(" = ".chars());
        condition.extend_from_slice(branch_key);
        let value = translate_value(branch_value, work)?;
        translated = tableau_if(&condition, &value, &translated);
    }
    Ok(Some(translated))
}

fn substitute(
    regex: &Regex,
    text: &[char],
    work: &mut Work,
    mut render: impl FnMut(&crate::pyre::Match, &[char]) -> Res<Vec<char>>,
) -> Res<Vec<char>> {
    regex.sub(text, work, |found, _| render(found, text))
}

fn int_key(text: &[char]) -> Res<String> {
    match int_repr(text, MAX_INT_DIGITS) {
        Some(value) => Ok(value),
        None => reject("integer_budget"),
    }
}

fn mapping_repr(entries: &[(String, Vec<char>)]) -> String {
    let body: Vec<String> = entries
        .iter()
        .map(|(key, label)| format!("{key}: {}", repr(label)))
        .collect();
    format!("{{{}}}", body.join(", "))
}

pub fn convert(formula: &str, work: &mut Work) -> Res<Outcome> {
    let original = chars(formula);
    let mut expression = strip(&original).to_vec();

    if let Some(found) = REGEXP_LEVEL.fullmatch(&expression, work)? {
        expression = chars(&format!(
            "str(parameters.get({}, '')).count('|') + 1",
            repr(found.text(&expression, 1))
        ));
    }

    if let Some(found) = LOOKUP_ZERO.fullmatch(&expression, work)? {
        expression = strip(found.text(&expression, 1)).to_vec();
    }

    let has_aggregate = HAS_AGGREGATE.search(&expression, work)?.is_some();
    let mut translated_row_level = false;
    if !has_aggregate && let Some(row_level) = translate_if(&expression, work)? {
        expression = row_level;
        translated_row_level = true;
    }

    if let Some(found) = DATE_HEADER.search(&expression, work)? {
        let field = found.text(&expression, 1).to_vec();
        let mut every = true;
        for part in [&DATEPART_DAY, &DATEPART_MONTH, &DATEPART_YEAR] {
            if part.search(&expression, work)?.is_none() {
                every = false;
                break;
            }
        }
        if every {
            expression = chars(&format!(
                "'Datos hasta ' + df.get({}).max().strftime('%d-%m-%Y')",
                repr(&field)
            ));
        }
    }

    if let Some(found) = CASE_INDEX.fullmatch(&expression, work)? {
        let body = found.text(&expression, 1).to_vec();
        let mut mapping: Vec<(String, Vec<char>)> = Vec::new();
        for branch in CASE_INDEX_BRANCH.find_all(&body, work)? {
            let key = int_key(branch.text(&body, 1))?;
            let label = branch.text(&body, 3).to_vec();
            if let Some(entry) = mapping.iter_mut().find(|(existing, _)| *existing == key) {
                entry.1 = label;
            } else {
                mapping.push((key, label));
            }
        }
        expression = chars(&format!(
            "(df.reset_index(drop=True).index.to_series(index=df.index) + 1).map({})",
            mapping_repr(&mapping)
        ));
    }

    if INDEX_CALL.fullmatch(&expression, work)?.is_some() {
        expression = literal("df.reset_index(drop=True).index.to_series(index=df.index) + 1");
    }

    if let Some(found) = LOD.fullmatch(&expression, work)? {
        let kind = keyword_upper(found.text(&expression, 1));
        let raw_dimensions = found.text(&expression, 2).to_vec();
        let aggregation = found.text(&expression, 3).to_vec();
        let value_column = found.text(&expression, 4).to_vec();
        let dimensions: Vec<Vec<char>> = COLUMN
            .find_all(&raw_dimensions, work)?
            .iter()
            .map(|dimension| dimension.text(&raw_dimensions, 1).to_vec())
            .collect();
        let aggregation_upper = keyword_upper(&aggregation);
        let method = match aggregation_upper.as_str() {
            "AVG" => "mean".to_owned(),
            "COUNTD" => "nunique".to_owned(),
            _ => keyword_lower(&aggregation),
        };
        if kind == "EXCLUDE" || (kind == "FIXED" && dimensions.is_empty()) {
            let Some((_, call)) = AGGREGATIONS
                .iter()
                .find(|(name, _)| *name == aggregation_upper)
            else {
                return Err(Fail::Oracle("KeyError", aggregation_upper));
            };
            expression = chars(&format!("df.get({}).{call}", repr(&value_column)));
        } else if !dimensions.is_empty() {
            let groupers: Vec<String> = dimensions
                .iter()
                .map(|dimension| format!("df.get({})", repr(dimension)))
                .collect();
            expression = chars(&format!(
                "df.get({}).groupby([{}], dropna=False).transform({})",
                repr(&value_column),
                groupers.join(", "),
                repr(&chars(&method))
            ));
        }
    }

    if let Some(found) = PARAMETER.fullmatch(&expression, work)? {
        let name = found.text(&expression, 2).to_vec();
        let default = found.text(&expression, 3).to_vec();
        let mut next = chars(&format!("parameters.get({}, ", repr(&name)));
        next.extend_from_slice(&default);
        next.push(')');
        expression = next;
    }

    if string(&expression).contains("[Parameters].")
        && PARAMETER_COMPARISON.fullmatch(&expression, work)?.is_some()
    {
        expression = chars(&format!(
            "_tableau_condition(df, {}, parameters)",
            repr(&expression)
        ));
        translated_row_level = true;
    }

    if let Some(found) = CASE_PARAMETER.fullmatch(&expression, work)? {
        let parameter_name = found.text(&expression, 1).to_vec();
        let body = found.text(&expression, 2).to_vec();
        let branches = CASE_PARAMETER_BRANCH.find_all(&body, work)?;
        if !branches.is_empty() {
            let mut built = literal("None");
            for branch in branches.iter().rev() {
                let raw_value = branch.text(&body, 1);
                let column_name = branch.text(&body, 2);
                let value = if NUMBER.fullmatch(raw_value, work)?.is_some() {
                    string(raw_value)
                } else {
                    repr(strip_chars(raw_value, &['\'', '"']))
                };
                let mut next = chars(&format!(
                    "df.get({}) if parameters.get({}) == {value} else (",
                    repr(column_name),
                    repr(&parameter_name)
                ));
                next.extend_from_slice(&built);
                next.push(')');
                built = next;
            }
            expression = built;
        }
    }

    if CASE_START.prefix(&expression, work)?.is_some()
        && let Some(translated) = translate_case(&expression, work)?
    {
        expression = translated;
        translated_row_level = true;
    }

    expression = substitute(&WINDOW_EXTREME, &expression, work, |found, text| {
        Ok(found.text(text, 1).to_vec())
    })?;
    let aggregations: [(&Regex, &str); 7] = [
        (&AGG_SUM, AGGREGATIONS[0].1),
        (&AGG_AVG, AGGREGATIONS[1].1),
        (&AGG_COUNT, AGGREGATIONS[2].1),
        (&AGG_COUNTD, AGGREGATIONS[3].1),
        (&AGG_MIN, AGGREGATIONS[4].1),
        (&AGG_MAX, AGGREGATIONS[5].1),
        (&AGG_MEDIAN, AGGREGATIONS[6].1),
    ];
    for (regex, call) in aggregations {
        expression = substitute(regex, &expression, work, |found, text| {
            Ok(chars(&format!(
                "df.get({}).{call}",
                repr(found.text(text, 1))
            )))
        })?;
    }

    expression = substitute(
        &AVG_NUMBER,
        &expression,
        work,
        |found, text| match float_repr(found.text(text, 1)) {
            Some(value) => Ok(chars(&value)),
            None => reject("float_conversion"),
        },
    )?;

    if let Some(found) = IF_ELSE.fullmatch(&expression, work)? {
        let condition = strip(found.text(&expression, 1)).to_vec();
        let when_true = strip(found.text(&expression, 2)).to_vec();
        let when_false = strip(found.text(&expression, 3)).to_vec();
        let condition = substitute(&EQUALS, &condition, work, |_, _| Ok(literal("==")))?;
        let when_true = substitute(&NULL_WORD, &when_true, work, |_, _| Ok(literal("None")))?;
        let when_false = substitute(&NULL_WORD, &when_false, work, |_, _| Ok(literal("None")))?;
        let mut next = vec!['('];
        next.extend(when_true);
        next.extend(" if ".chars());
        next.extend(condition);
        next.extend(" else ".chars());
        next.extend(when_false);
        next.push(')');
        expression = next;
    }

    expression = substitute(&TRUE_WORD, &expression, work, |_, _| Ok(literal("True")))?;
    expression = substitute(&FALSE_WORD, &expression, work, |_, _| Ok(literal("False")))?;
    if !translated_row_level && UNTRANSLATED.search(&expression, work)?.is_some() {
        let mut dependencies: Vec<Vec<char>> = CALCULATION
            .find_all(&original, work)?
            .iter()
            .map(|found| found.text(&original, 1).to_vec())
            .collect();
        dependencies.sort();
        dependencies.dedup();
        if !dependencies.is_empty() {
            let names: Vec<String> = dependencies.iter().map(|name| string(name)).collect();
            return Ok(Outcome::Unsupported(format!(
                "Dependencia de cálculo no materializada en el DataFrame: {}",
                names.join(", ")
            )));
        }
        return Ok(Outcome::Unsupported(
            "Quedaron referencias Tableau sin traducir".to_owned(),
        ));
    }
    Ok(Outcome::Candidate(string(&expression)))
}
