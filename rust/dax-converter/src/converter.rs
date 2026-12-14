use crate::model::{Res, Scalar, Work, key_error, py_repr_str, type_error};
use regex::{Captures, Regex};
use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

pub const FUNCTION_MAP: [(&str, &str); 62] = [
    ("SUM", "SUM"),
    ("AVG", "AVERAGE"),
    ("COUNT", "COUNT"),
    ("COUNTD", "DISTINCTCOUNT"),
    ("MIN", "MIN"),
    ("MAX", "MAX"),
    ("MEDIAN", "MEDIAN"),
    ("STDEV", "STDEV.P"),
    ("VAR", "VAR.P"),
    ("IF", "IF"),
    ("IIF", "IF"),
    ("CASE", "SWITCH"),
    ("IFNULL", "IF(ISBLANK({expr}), {default}, {expr})"),
    ("ZN", "IF(ISBLANK({expr}), 0, {expr})"),
    ("ISNULL", "ISBLANK"),
    ("LEN", "LEN"),
    ("LEFT", "LEFT"),
    ("RIGHT", "RIGHT"),
    ("MID", "MID"),
    ("UPPER", "UPPER"),
    ("LOWER", "LOWER"),
    ("TRIM", "TRIM"),
    ("LTRIM", "TRIM"),
    ("RTRIM", "TRIM"),
    ("CONTAINS", "CONTAINSSTRING"),
    ("STARTSWITH", "STARTSWITH"),
    ("ENDSWITH", "ENDSWITH"),
    ("FIND", "SEARCH"),
    ("REPLACE", "SUBSTITUTE"),
    ("SPLIT", "---MANUAL---"),
    ("TODAY", "TODAY"),
    ("NOW", "NOW"),
    ("YEAR", "YEAR"),
    ("MONTH", "MONTH"),
    ("DAY", "DAY"),
    ("DATEADD", "DATEADD"),
    ("DATEDIFF", "DATEDIFF"),
    ("DATETRUNC", "---MANUAL---"),
    ("DATEPART", "---MANUAL---"),
    ("MAKETIME", "TIME"),
    ("MAKEDATE", "DATE"),
    ("ABS", "ABS"),
    ("ROUND", "ROUND"),
    ("CEILING", "CEILING"),
    ("FLOOR", "FLOOR"),
    ("POWER", "POWER"),
    ("SQRT", "SQRT"),
    ("LOG", "LOG"),
    ("EXP", "EXP"),
    ("MOD", "MOD"),
    ("SIGN", "SIGN"),
    ("FIXED", "=== LOD FIXED ==="),
    ("INCLUDE", "=== LOD INCLUDE ==="),
    ("EXCLUDE", "=== LOD EXCLUDE ==="),
    ("LOOKUP", "=== TABLE CALC ==="),
    ("RUNNING_SUM", "=== TABLE CALC ==="),
    ("RUNNING_AVG", "=== TABLE CALC ==="),
    ("WINDOW_SUM", "=== TABLE CALC ==="),
    ("WINDOW_AVG", "=== TABLE CALC ==="),
    ("INDEX", "=== TABLE CALC ==="),
    ("FIRST", "=== TABLE CALC ==="),
    ("LAST", "=== TABLE CALC ==="),
];

const LOD_FIXED_GUIDE: &str = concat!(
    "\n**LOD FIXED → DAX CALCULATE con ALL**\n\n",
    "Tableau:\n```\n{FIXED [Customer] : SUM([Sales])}\n```\n\n",
    "DAX:\n```dax\nCustomer Sales =\nCALCULATE(\n    SUM(Table[Sales]),\n",
    "    ALLEXCEPT(Table, Table[Customer])\n)\n```\n",
);

const TABLE_CALC_GUIDE: &str = concat!(
    "\n**Table Calculations → DAX con funciones EARLIER/RANKX**\n\n",
    "Running Sum:\n```dax\nRunning Sales =\nCALCULATE(\n    SUM(Table[Sales]),\n",
    "    FILTER(\n        ALL(Table[Date]),\n        Table[Date] <= MAX(Table[Date])\n    )\n)\n```\n\n",
    "Index/Row Number:\n```dax\nRow Number =\nRANKX(ALL(Table), Table[ID])\n```\n",
);

const EXPERT_IF_GUIDE: &str = concat!(
    "\n**Alta Complejidad Condicional → Lookup Table**\n\n",
    "En lugar de traducir este IF/CASE complejo a DAX, es mejor práctica:\n\n",
    "1. **Crear tabla de mapping en BD**:\n```sql\nCREATE TABLE dim_mapping AS\nSELECT DISTINCT\n",
    "    original_value,\n    mapped_value\nFROM (VALUES\n    ('Valor1', 'Resultado1'),\n",
    "    ('Valor2', 'Resultado2'),\n    ...\n) AS t(original_value, mapped_value);\n```\n\n",
    "2. **En Power BI usar LOOKUPVALUE**:\n```dax\nResultado =\nLOOKUPVALUE(\n",
    "    dim_mapping[mapped_value],\n    dim_mapping[original_value],\n    Table[Campo]\n)\n```\n\n",
    "**Beneficios**:\n- Lógica centralizada en BD (un solo lugar para modificar)\n",
    "- Mejor rendimiento (lookup vs evaluación condicional)\n- Más fácil de mantener y auditar\n",
);

const UNSUPPORTED_FUNCTIONS: [&str; 4] = ["DATETRUNC", "STDEV", "VAR", "FIND"];

static RE_DQ_STRING: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#""(?:[^"]|"")*""#).unwrap());
static RE_BRACKET_ANY: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\[[^\]]+\]").unwrap());
static RE_BRACKET_CAP: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\[([^\]]+)\]").unwrap());

static RE_RESIDUAL_SIMPLE: LazyLock<[Regex; 6]> = LazyLock::new(|| {
    [
        Regex::new(r"(?i)\bELSEIF\b").unwrap(),
        Regex::new(r"(?i)\bTHEN\b").unwrap(),
        Regex::new(r"(?i)\bEND\b").unwrap(),
        Regex::new(r"(?i)\b(CASE|WHEN)\b").unwrap(),
        Regex::new(r"(?i)\b(IIF|STR|DATEPART|DATETRUNC|IFNULL|ZN)\s*\(").unwrap(),
        Regex::new(r"(?i)\b(FIXED|INCLUDE|EXCLUDE)\b").unwrap(),
    ]
});
static RE_RESIDUAL_TABLE_CALC: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\b(?:RUNNING_\w*|WINDOW_\w*|LOOKUP|INDEX|FIRST|LAST)\s*\(").unwrap()
});

static RE_IF_START: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\AIF\b").unwrap());
static RE_END_TRAIL: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\bEND\s*\z").unwrap());
static RE_IF_CHAIN_HEAD: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)(?:^IF|\bELSEIF)\s+").unwrap());
static RE_THEN_SEP: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\A\s+THEN\s+").unwrap());
static RE_IF_CHAIN_LA: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\A(?:\s+ELSEIF\b|\s+ELSE\b|\s+END\s*\z)").unwrap());
static RE_IF_CHAIN_ELSE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?is)\bELSE\s+(.+?)\s+END\s*\z").unwrap());

static RE_SIMPLE_LOD: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?is)\A\{\s*(FIXED|INCLUDE|EXCLUDE)\s*(.*?)\s*:\s*(SUM|AVG|MIN|MAX|COUNT|COUNTD|MEDIAN)\s*\(\s*\[([^\]]+)\]\s*\)\s*\}\z",
    )
    .unwrap()
});
static RE_LOOKUP_ZERO: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?is)\ALOOKUP\s*\(\s*(.+)\s*,\s*0\s*\)\z").unwrap());
static RE_WINDOW_UNSUPPORTED: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\bWINDOW_(SUM|AVG)\s*\(").unwrap());
static RE_UNSUPPORTED_FUNCS: LazyLock<[Regex; 4]> = LazyLock::new(|| {
    [
        Regex::new(r"(?i)\bDATETRUNC\s*\(").unwrap(),
        Regex::new(r"(?i)\bSTDEV\s*\(").unwrap(),
        Regex::new(r"(?i)\bVAR\s*\(").unwrap(),
        Regex::new(r"(?i)\bFIND\s*\(").unwrap(),
    ]
});
static RE_AVG_ZERO: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\AAVG\s*\(\s*0\s*\)\z").unwrap());
static RE_NUMERIC: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\A-?\d+(?:\.\d+)?\z").unwrap());
static RE_QUOTED: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"\A['"].*['"]\z"#).unwrap());
static RE_SINGLE_BRACKET: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\A\[[^\]]+\]\z").unwrap());
static RE_SINGLE_QUOTED: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"'([^']*)'").unwrap());
static RE_DATEPART: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"(?i)\bDATEPART\s*\(\s*["']([\w-]+)["']\s*,\s*([^,()]*(?:\([^()]*\)[^,()]*)*)\s*\)"#,
    )
    .unwrap()
});
static RE_STR_FUNC: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\bSTR\s*\(\s*([^()]*(?:\([^()]*\)[^()]*)*)\s*\)").unwrap());
static RE_IIF_FUNC: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\bIIF\s*\(").unwrap());
static RE_PARAM_DOT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\[Parameters\]\.\[([^\]]+)\]").unwrap());
static RE_SPLIT_SUPPORTED: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?i)\bSPLIT\s*\(\s*(\[[^\]]+\])\s*,\s*("[^"]*")\s*,\s*(\d+)\s*\)"#).unwrap()
});
static RE_SPLIT_ANY: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\bSPLIT\s*\(").unwrap());
static RE_CASE_OUTER: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?is)\ACASE\s+(.+?)\s+END\s*\z").unwrap());
static RE_CASE_HEAD: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\bWHEN\s+").unwrap());
static RE_CASE_LA: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\A(?:\s+WHEN\b|\s+ELSE\b|\s*\z)").unwrap());
static RE_CASE_ELSE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?is)\bELSE\s+(.+?)\s*\z").unwrap());
static RE_FIRST_WHEN: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\s+WHEN\s+").unwrap());
static RE_HAS_ELSEIF: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\bELSEIF\b").unwrap());
static RE_SIMPLE_IF: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?is)\AIF\s+(.+?)\s+THEN\s+(.+?)\s+ELSE\s+(.+?)\s+END\s*\z").unwrap()
});
static RE_NULL_WORD: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\bNULL\b").unwrap());
static RE_WINDOW_MAX_MIN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(WINDOW_MAX|WINDOW_MIN)\s*\(([^)]+(?:\([^)]*\))*[^)]*)\)").unwrap()
});
static RE_SUM_BRACKET_START: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\ASUM\s*\(\s*\[([^\]]+)\]\s*\)").unwrap());
static RE_STARTSWITH: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\bSTARTSWITH\s*\(\s*([^,()]+)\s*,\s*([^,()]+)\s*\)").unwrap()
});
static RE_ENDSWITH: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\bENDSWITH\s*\(\s*([^,()]+)\s*,\s*([^,()]+)\s*\)").unwrap());
static RE_STARTS_OR_ENDS_ANY: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\b(STARTSWITH|ENDSWITH)\s*\(").unwrap());
static RE_DATEDIFF: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"(?i)\bDATEDIFF\s*\(\s*['"](\w+)['"]\s*,\s*([^,()]*(?:\([^()]*\)[^,()]*)*)\s*,\s*([^,()]*(?:\([^()]*\)[^,()]*)*)\s*\)"#,
    )
    .unwrap()
});
static RE_DATEDIFF_ANY: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"(?i)\bDATEDIFF\s*\(\s*['"]"#).unwrap());
static RE_IFNULL: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)IFNULL\s*\(([^,]+),\s*([^)]+)\)").unwrap());
static RE_ZN: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)ZN\s*\(([^)]+)\)").unwrap());
static RE_CASE_ARG_LA: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?m)\A(?:\s*,|\s*$)").unwrap());
static RE_AND_OP: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\s+AND\s+").unwrap());
static RE_OR_OP: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\s+OR\s+").unwrap());
static RE_SUGGEST_LOD: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\{\s*(FIXED|INCLUDE|EXCLUDE)\b").unwrap());

static FUNC_MAP_SEARCH: LazyLock<Vec<(&'static str, &'static str, Regex, Regex)>> =
    LazyLock::new(|| {
        FUNCTION_MAP
            .iter()
            .map(|&(t_func, dax_func)| {
                let upper_re = Regex::new(&format!(r"\b{t_func}\s*\(")).unwrap();
                let icase_re = Regex::new(&format!(r"(?i)\b{t_func}\s*\(")).unwrap();
                (t_func, dax_func, upper_re, icase_re)
            })
            .collect()
    });

static FUNC_RENAME_PAIRS: LazyLock<Vec<(Regex, &'static str)>> = LazyLock::new(|| {
    [
        ("SUM", "SUM("),
        ("AVG", "AVERAGE("),
        ("COUNTD", "DISTINCTCOUNT("),
        ("COUNT", "COUNT("),
        ("MEDIAN", "MEDIAN("),
        ("CONTAINS", "CONTAINSSTRING("),
        ("REPLACE", "SUBSTITUTE("),
        ("LTRIM", "TRIM("),
        ("RTRIM", "TRIM("),
        ("ISNULL", "ISBLANK("),
    ]
    .into_iter()
    .map(|(t_func, dax_prefix)| {
        (
            Regex::new(&format!(r"(?i)\b{t_func}\s*\(")).unwrap(),
            dax_prefix,
        )
    })
    .collect()
});

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConversionDiagnostic {
    pub status: String,
    pub category: String,
    pub original: String,
    pub dax: Option<String>,
    pub reason: String,
    pub manual_steps: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DaxSuggestion {
    pub original: String,
    pub dax_suggestion: Option<String>,
    pub complexity: String,
    pub notes: Vec<String>,
    pub manual_steps: Vec<String>,
    pub guide: Option<String>,
    pub translation_status: String,
}

fn is_py_whitespace(ch: char) -> bool {
    ch.is_whitespace() || matches!(ch, '\u{001c}'..='\u{001f}')
}

fn py_trim(s: &str) -> &str {
    s.trim_matches(is_py_whitespace)
}

fn py_trim_start(s: &str) -> &str {
    s.trim_start_matches(is_py_whitespace)
}

fn datepart_function(interval: &str) -> Option<&'static str> {
    let mut folded = String::with_capacity(interval.len());
    for ch in interval.chars() {
        match ch {
            '\u{017f}' => folded.push('s'),
            '\u{212a}' => folded.push('k'),
            _ => folded.extend(ch.to_lowercase()),
        }
    }
    match folded.as_str() {
        "year" => Some("YEAR"),
        "quarter" => Some("QUARTER"),
        "month" => Some("MONTH"),
        "week" => Some("WEEKNUM"),
        "weekday" => Some("WEEKDAY"),
        "day" => Some("DAY"),
        "hour" => Some("HOUR"),
        "minute" => Some("MINUTE"),
        "second" => Some("SECOND"),
        _ => None,
    }
}

fn datediff_interval(interval: &str) -> Option<&'static str> {
    match interval.to_lowercase().as_str() {
        "year" => Some("YEAR"),
        "quarter" => Some("QUARTER"),
        "month" => Some("MONTH"),
        "day" => Some("DAY"),
        "hour" => Some("HOUR"),
        "minute" => Some("MINUTE"),
        "second" => Some("SECOND"),
        _ => None,
    }
}

pub fn contains_tableau_residual_syntax(expression: &str) -> bool {
    let without_strings = RE_DQ_STRING.replace_all(expression, r#""""#);
    let without_identifiers = RE_BRACKET_ANY.replace_all(&without_strings, "[]");
    if RE_RESIDUAL_SIMPLE
        .iter()
        .any(|re| re.is_match(&without_identifiers))
    {
        return true;
    }
    RE_RESIDUAL_TABLE_CALC
        .find_iter(&without_identifiers)
        .any(|m| !without_identifiers[..m.start()].ends_with('.'))
}

fn find_clauses_with_lookahead<'a>(
    text: &'a str,
    head_re: &Regex,
    lookahead_re: &Regex,
    work: &mut Work,
) -> Res<(Vec<(&'a str, &'a str)>, usize)> {
    let mut clauses = Vec::new();
    let mut cursor = 0usize;
    let mut last_end = 0usize;
    let len = text.len();
    while cursor < len {
        work.tick()?;
        let Some(head) = head_re.find_at(text, cursor) else {
            break;
        };
        let kw_end = head.end();
        let mut matched = None;
        for (cond_offset, _) in text[kw_end..].char_indices().skip(1) {
            work.tick()?;
            let cond_end = kw_end + cond_offset;
            if let Some(then_m) = RE_THEN_SEP.find(&text[cond_end..]) {
                let then_end = cond_end + then_m.end();
                for (res_offset, _) in text[then_end..].char_indices().skip(1) {
                    work.tick()?;
                    let res_end = then_end + res_offset;
                    if lookahead_re.is_match(&text[res_end..]) {
                        matched =
                            Some((&text[kw_end..cond_end], &text[then_end..res_end], res_end));
                        break;
                    }
                }
                if matched.is_none() && then_end < len && lookahead_re.is_match(&text[len..]) {
                    matched = Some((&text[kw_end..cond_end], &text[then_end..len], len));
                }
                if matched.is_some() {
                    break;
                }
            }
        }
        if let Some((cond, res, next_cursor)) = matched {
            clauses.push((cond, res));
            last_end = next_cursor;
            cursor = next_cursor;
        } else if let Some(ch) = text[head.start()..].chars().next() {
            cursor = head.start() + ch.len_utf8();
        } else {
            break;
        }
    }
    Ok((clauses, last_end))
}

fn convert_tableau_if_chain(expression: &str, work: &mut Work) -> Res<Option<String>> {
    if !RE_IF_START.is_match(expression) || !RE_END_TRAIL.is_match(expression) {
        return Ok(None);
    }
    let (clauses, _) =
        find_clauses_with_lookahead(expression, &RE_IF_CHAIN_HEAD, &RE_IF_CHAIN_LA, work)?;
    if clauses.is_empty() {
        return Ok(None);
    }
    let else_expression = RE_IF_CHAIN_ELSE
        .captures(expression)
        .and_then(|caps| caps.get(1))
        .map_or("BLANK()", |m| py_trim(m.as_str()));
    let mut switch_lines = Vec::with_capacity(clauses.len() + 4);
    switch_lines.push("SWITCH(".to_owned());
    switch_lines.push("    TRUE(),".to_owned());
    for (condition, result) in clauses {
        switch_lines.push(format!("    {}, {},", py_trim(condition), py_trim(result)));
    }
    switch_lines.push(format!("    {else_expression}"));
    switch_lines.push(")".to_owned());
    Ok(Some(switch_lines.join("\n")))
}

fn convert_simple_lod(formula: &str, safe_table: &str) -> Option<String> {
    let caps = RE_SIMPLE_LOD.captures(formula)?;
    let lod_kind = caps.get(1)?.as_str().to_uppercase();
    let dimensions_text = caps.get(2)?.as_str();
    let aggregate = caps.get(3)?.as_str().to_uppercase();
    let value_field = caps.get(4)?.as_str();

    let dax_aggregate = match aggregate.as_str() {
        "AVG" => "AVERAGE",
        "COUNTD" => "DISTINCTCOUNT",
        other => other,
    };
    let aggregate_expr = format!("{dax_aggregate}('{safe_table}'[{value_field}])");
    let dimension_refs: Vec<String> = RE_BRACKET_CAP
        .captures_iter(dimensions_text)
        .filter_map(|c| c.get(1).map(|m| format!("'{safe_table}'[{}]", m.as_str())))
        .collect();

    if lod_kind == "FIXED" {
        if dimension_refs.is_empty() {
            return Some(format!("CALCULATE({aggregate_expr}, ALL('{safe_table}'))"));
        }
        return Some(format!(
            "CALCULATE({aggregate_expr}, ALLEXCEPT('{safe_table}', {}))",
            dimension_refs.join(", ")
        ));
    }
    if lod_kind == "EXCLUDE" {
        if dimension_refs.is_empty() {
            return Some(aggregate_expr);
        }
        return Some(format!(
            "CALCULATE({aggregate_expr}, REMOVEFILTERS({}))",
            dimension_refs.join(", ")
        ));
    }
    if dimension_refs.len() == 1 {
        return Some(format!(
            "SUMX(VALUES({}), CALCULATE({aggregate_expr}))",
            dimension_refs[0]
        ));
    }
    None
}

pub fn convert_tableau_to_dax(
    tableau_formula: &str,
    table_name: &str,
    known_measures: &HashSet<String>,
    known_columns: &HashSet<String>,
    work: &mut Work,
) -> Res<Option<String>> {
    work.tick()?;
    let safe_table = table_name.replace('\'', "''");
    let mut formula = py_trim(tableau_formula).to_owned();

    if let Some(caps) = RE_LOOKUP_ZERO.captures(&formula)
        && let Some(inner) = caps.get(1)
    {
        formula = py_trim(inner.as_str()).to_owned();
    }

    if formula.starts_with('{') && formula.ends_with('}') {
        return Ok(convert_simple_lod(&formula, &safe_table));
    }

    let formula_upper = formula.to_uppercase();
    if ["RUNNING_", "INDEX()", "FIRST()", "LAST()", "LOOKUP("]
        .iter()
        .any(|kw| formula_upper.contains(kw))
    {
        return Ok(None);
    }
    if RE_WINDOW_UNSUPPORTED.is_match(&formula) {
        return Ok(None);
    }
    if RE_UNSUPPORTED_FUNCS.iter().any(|re| re.is_match(&formula)) {
        return Ok(None);
    }
    if RE_AVG_ZERO.is_match(&formula) {
        return Ok(Some("0".to_owned()));
    }
    if RE_NUMERIC.is_match(&formula) {
        return Ok(Some(formula));
    }
    if RE_QUOTED.is_match(&formula) {
        return Ok(Some(formula));
    }
    if RE_SINGLE_BRACKET.is_match(&formula) {
        let col_name = formula.trim_matches(&['[', ']'][..]);
        return Ok(Some(format!("'{safe_table}'[{col_name}]")));
    }

    let mut work_text = formula.clone();

    work_text = RE_SINGLE_QUOTED
        .replace_all(&work_text, r#""$1""#)
        .into_owned();

    work_text = RE_DATEPART
        .replace_all(&work_text, |caps: &Captures| {
            let full = caps.get(0).map_or("", |m| m.as_str());
            let interval = caps.get(1).map_or("", |m| m.as_str());
            let arg = caps.get(2).map_or("", |m| m.as_str());
            match datepart_function(interval) {
                Some(dax_fn) => format!("{dax_fn}({})", py_trim(arg)),
                None => full.to_owned(),
            }
        })
        .into_owned();

    work_text = RE_STR_FUNC
        .replace_all(&work_text, "CONVERT(${1}, STRING)")
        .into_owned();
    work_text = RE_IIF_FUNC.replace_all(&work_text, "IF(").into_owned();

    let mut sorted_measures: Vec<&String> = known_measures.iter().collect();
    sorted_measures.sort_by_key(|a| std::cmp::Reverse(a.chars().count()));
    for measure_name in sorted_measures {
        work.tick()?;
        let pat = format!(r"(?i)\bSUM\s*\(\s*\[{}\]\s*\)", regex::escape(measure_name));
        let re = Regex::new(&pat).map_err(|_| crate::model::Fail::Reject("regex_compile"))?;
        work_text = re
            .replace_all(&work_text, |_: &Captures| format!("[{measure_name}]"))
            .into_owned();
    }

    work_text = RE_PARAM_DOT.replace_all(&work_text, "[$1]").into_owned();

    work_text = RE_SPLIT_SUPPORTED
        .replace_all(
            &work_text,
            r#"PATHITEM(SUBSTITUTE(${1}, ${2}, "|"), ${3}, TEXT)"#,
        )
        .into_owned();
    if RE_SPLIT_ANY.is_match(&work_text) {
        return Ok(None);
    }

    if let Some(caps) = RE_CASE_OUTER.captures(&work_text)
        && let Some(inner_match) = caps.get(1)
    {
        let inner = py_trim(inner_match.as_str());
        let (clauses, last_end) =
            find_clauses_with_lookahead(inner, &RE_CASE_HEAD, &RE_CASE_LA, work)?;
        let tail = if clauses.is_empty() {
            inner
        } else {
            &inner[last_end..]
        };
        let else_expr = RE_CASE_ELSE
            .captures(tail)
            .and_then(|c| c.get(1))
            .map_or("BLANK()", |m| py_trim(m.as_str()));
        let expr_full = RE_FIRST_WHEN
            .find(inner)
            .map_or("", |m| py_trim(&inner[..m.start()]));
        let mut switch_lines = Vec::with_capacity(clauses.len() + 4);
        switch_lines.push("SWITCH(".to_owned());
        switch_lines.push("    TRUE(),".to_owned());
        for (cond, result) in clauses {
            switch_lines.push(format!(
                "    {expr_full} = {}, {},",
                py_trim(cond),
                py_trim(result)
            ));
        }
        switch_lines.push(format!("    {else_expr}"));
        switch_lines.push(")".to_owned());
        work_text = switch_lines.join("\n");
    }

    if RE_HAS_ELSEIF.is_match(&work_text) {
        match convert_tableau_if_chain(&work_text, work)? {
            Some(converted_chain) => work_text = converted_chain,
            None => return Ok(None),
        }
    }

    if let Some(caps) = RE_SIMPLE_IF.captures(&work_text) {
        let cond = py_trim(caps.get(1).map_or("", |m| m.as_str()));
        let true_part = py_trim(caps.get(2).map_or("", |m| m.as_str()));
        let false_raw = py_trim(caps.get(3).map_or("", |m| m.as_str()));
        let false_part = RE_NULL_WORD.replace_all(false_raw, "BLANK()");
        work_text = format!("IF(\n    {cond},\n    {true_part},\n    {false_part}\n)");
    }

    work_text = RE_WINDOW_MAX_MIN
        .replace_all(&work_text, |caps: &Captures| {
            let func_name = caps.get(1).map_or("", |m| m.as_str()).to_uppercase();
            let inner_expr = caps.get(2).map_or("", |m| m.as_str());
            let dax_func = if func_name == "WINDOW_MAX" {
                "MAXX"
            } else {
                "MINX"
            };
            if let Some(sum_caps) = RE_SUM_BRACKET_START.captures(inner_expr) {
                let col_ref = py_trim(sum_caps.get(1).map_or("", |m| m.as_str()));
                if col_ref.starts_with("Calculation_") || known_measures.contains(col_ref) {
                    return format!("{dax_func}(ALLSELECTED('{safe_table}'), [{col_ref}])");
                }
                return format!(
                    "{dax_func}(ALLSELECTED('{safe_table}'), CALCULATE(SUM('{safe_table}'[{col_ref}])))"
                );
            }
            format!("{dax_func}(ALLSELECTED('{safe_table}'), {inner_expr})")
        })
        .into_owned();

    for (re, dax_prefix) in FUNC_RENAME_PAIRS.iter() {
        work_text = re.replace_all(&work_text, *dax_prefix).into_owned();
    }

    work_text = RE_STARTSWITH
        .replace_all(&work_text, "LEFT(${1}, LEN(${2})) = ${2}")
        .into_owned();
    work_text = RE_ENDSWITH
        .replace_all(&work_text, "RIGHT(${1}, LEN(${2})) = ${2}")
        .into_owned();
    if RE_STARTS_OR_ENDS_ANY.is_match(&work_text) {
        return Ok(None);
    }

    work_text = RE_DATEDIFF
        .replace_all(&work_text, |caps: &Captures| {
            let full = caps.get(0).map_or("", |m| m.as_str());
            let interval = caps.get(1).map_or("", |m| m.as_str());
            let start_arg = caps.get(2).map_or("", |m| m.as_str());
            let end_arg = caps.get(3).map_or("", |m| m.as_str());
            match datediff_interval(interval) {
                Some(dax_int) => format!("DATEDIFF({start_arg}, {end_arg}, {dax_int})"),
                None => full.to_owned(),
            }
        })
        .into_owned();
    if RE_DATEDIFF_ANY.is_match(&work_text) {
        return Ok(None);
    }

    work_text = RE_IFNULL
        .replace_all(&work_text, "IF(ISBLANK(${1}), ${2}, ${1})")
        .into_owned();
    work_text = RE_ZN
        .replace_all(&work_text, "IF(ISBLANK(${1}), 0, ${1})")
        .into_owned();
    work_text = RE_NULL_WORD.replace_all(&work_text, "BLANK()").into_owned();

    let parameterized_scalar = formula_upper.contains("[PARAMETERS].")
        && !py_trim_start(&formula_upper).starts_with("CASE ");

    work_text = RE_BRACKET_CAP
        .replace_all(&work_text, |caps: &Captures| {
            let ref_name = caps.get(1).map_or("", |m| m.as_str());
            if known_measures.contains(ref_name)
                || ref_name.starts_with("Parameter")
                || ref_name.starts_with("Calculation_")
            {
                return format!("[{ref_name}]");
            }
            if parameterized_scalar && known_columns.contains(ref_name) {
                return format!("SELECTEDVALUE('{safe_table}'[{ref_name}])");
            }
            format!("'{safe_table}'[{ref_name}]")
        })
        .into_owned();

    if py_trim_start(&formula_upper).starts_with("CASE ") {
        let pat = format!(r"(,\s*)('{}'\[[^\]]+\])", regex::escape(&safe_table));
        let re_case_arg =
            Regex::new(&pat).map_err(|_| crate::model::Fail::Reject("regex_compile"))?;
        let mut out = String::with_capacity(work_text.len());
        let mut pos = 0usize;
        while let Some(m) = re_case_arg.find_at(&work_text, pos) {
            work.tick()?;
            let rest = &work_text[m.end()..];
            if RE_CASE_ARG_LA.is_match(rest) {
                out.push_str(&work_text[pos..m.start()]);
                if let Some(caps) = re_case_arg.captures_at(&work_text, m.start()) {
                    let g1 = caps.get(1).map_or("", |c| c.as_str());
                    let g2 = caps.get(2).map_or("", |c| c.as_str());
                    out.push_str(g1);
                    out.push_str("SUM(");
                    out.push_str(g2);
                    out.push(')');
                }
                pos = m.end();
            } else if let Some(ch) = work_text[m.start()..].chars().next() {
                let next = m.start() + ch.len_utf8();
                out.push_str(&work_text[pos..next]);
                pos = next;
            } else {
                break;
            }
        }
        out.push_str(&work_text[pos..]);
        work_text = out;
    }

    work_text = RE_AND_OP.replace_all(&work_text, " && ").into_owned();
    work_text = RE_OR_OP.replace_all(&work_text, " || ").into_owned();
    work_text = work_text.replace("<>", "!=");

    let converted = py_trim(&work_text).to_owned();
    if contains_tableau_residual_syntax(&converted) {
        return Ok(None);
    }
    Ok(Some(converted))
}

pub fn convert_tableau_to_dax_diagnostic(
    tableau_formula: &str,
    table_name: &str,
    known_measures: &HashSet<String>,
    known_columns: &HashSet<String>,
    work: &mut Work,
) -> Res<ConversionDiagnostic> {
    let formula = py_trim(tableau_formula);
    let formula_upper = formula.to_uppercase();

    let category = if formula.starts_with('{') && formula.ends_with('}') {
        "lod"
    } else if [
        "RUNNING_", "WINDOW_", "INDEX()", "FIRST()", "LAST()", "LOOKUP(",
    ]
    .iter()
    .any(|kw| formula_upper.contains(kw))
    {
        "table_calc"
    } else {
        "calculation"
    };

    let dax = convert_tableau_to_dax(
        tableau_formula,
        table_name,
        known_measures,
        known_columns,
        work,
    )?;

    if let Some(dax_text) = dax {
        return Ok(ConversionDiagnostic {
            status: "supported".to_owned(),
            category: category.to_owned(),
            original: tableau_formula.to_owned(),
            dax: Some(dax_text),
            reason: String::new(),
            manual_steps: Vec::new(),
        });
    }

    if category == "table_calc" {
        return Ok(ConversionDiagnostic {
            status: "unsupported".to_owned(),
            category: category.to_owned(),
            original: tableau_formula.to_owned(),
            dax: None,
            reason: "Table calculation sin equivalente DAX directo".to_owned(),
            manual_steps: vec![
                "Identificar el compute-using (partitioning/addressing) de Tableau".to_owned(),
                "Recrear la lógica con CALCULATE + FILTER/ALL".to_owned(),
                "Considerar RANKX para cálculos basados en filas".to_owned(),
            ],
        });
    }

    if category == "lod" {
        return Ok(ConversionDiagnostic {
            status: "manual".to_owned(),
            category: category.to_owned(),
            original: tableau_formula.to_owned(),
            dax: None,
            reason: "Expresión LOD demasiado compleja para conversión automática".to_owned(),
            manual_steps: vec![
                "Identificar la(s) dimensión(es) de agrupación en la cláusula LOD".to_owned(),
                "Usar CALCULATE con ALLEXCEPT/REMOVEFILTERS para comportamiento similar".to_owned(),
                "Verificar resultados con datos de prueba".to_owned(),
            ],
        });
    }

    for (func, re) in UNSUPPORTED_FUNCTIONS
        .iter()
        .zip(RE_UNSUPPORTED_FUNCS.iter())
    {
        if re.is_match(formula) {
            return Ok(ConversionDiagnostic {
                status: "unsupported".to_owned(),
                category: category.to_owned(),
                original: tableau_formula.to_owned(),
                dax: None,
                reason: format!("Función {func} sin equivalente DAX comprobable"),
                manual_steps: vec![format!(
                    "Reemplazar {func} manualmente por una expresión DAX equivalente"
                )],
            });
        }
    }

    Ok(ConversionDiagnostic {
        status: "manual".to_owned(),
        category: category.to_owned(),
        original: tableau_formula.to_owned(),
        dax: None,
        reason: "Expresión no convertida automáticamente".to_owned(),
        manual_steps: vec![
            "Revisar la fórmula Tableau y crear una expresión DAX equivalente".to_owned(),
        ],
    })
}

pub fn diagnose_filter(
    field: &str,
    kind: &str,
    values: &[String],
    min_value: Option<&str>,
    max_value: Option<&str>,
    is_action: bool,
    escapes: &HashMap<char, String>,
) -> ConversionDiagnostic {
    if is_action {
        return ConversionDiagnostic {
            status: "unsupported".to_owned(),
            category: "filter".to_owned(),
            original: format!("Action filter: {field}"),
            dax: None,
            reason: "Action filters se omiten; Power BI usa filtrado cruzado nativo".to_owned(),
            manual_steps: vec![
                "Configurar el filtrado cruzado entre visuales en Power BI Desktop".to_owned(),
            ],
        };
    }

    if kind == "categorical" && !values.is_empty() {
        let formatted: Vec<String> = values.iter().map(|v| py_repr_str(v, escapes)).collect();
        return ConversionDiagnostic {
            status: "supported".to_owned(),
            category: "filter".to_owned(),
            original: format!("Categorical filter on {field} ({} values)", values.len()),
            dax: Some(format!(
                "filterConfig.In({field}, [{}])",
                formatted.join(", ")
            )),
            reason: String::new(),
            manual_steps: Vec::new(),
        };
    }

    let kind_label = if kind.is_empty() { "unknown" } else { kind };
    let min_str = min_value.unwrap_or("None");
    let max_str = max_value.unwrap_or("None");
    ConversionDiagnostic {
        status: "manual".to_owned(),
        category: "filter".to_owned(),
        original: format!("{kind_label} filter on {field} (min={min_str}, max={max_str})"),
        dax: None,
        reason: format!(
            "Filtros {kind_label} requieren resolución de tipo y granularidad en Desktop"
        ),
        manual_steps: vec![
            format!("Crear un filtro sobre {field} en Power BI Desktop"),
            "Configurar el tipo de filtro adecuado (básico/rango/fecha relativa)".to_owned(),
        ],
    }
}

pub fn suggest_dax(tableau_formula: &str, work: &mut Work) -> Res<DaxSuggestion> {
    work.tick()?;
    let formula_upper = dataviz_pycompat::py_upper(tableau_formula);
    let mut result = DaxSuggestion {
        original: tableau_formula.to_owned(),
        dax_suggestion: None,
        complexity: "easy".to_owned(),
        notes: Vec::new(),
        manual_steps: Vec::new(),
        guide: None,
        translation_status: "supported".to_owned(),
    };

    let elseif_count =
        formula_upper.matches("ELSEIF").count() + formula_upper.matches("ELSE IF").count();
    if elseif_count >= 5 {
        result.complexity = "expert".to_owned();
        result.notes = vec![
            "⚠️ Alta complejidad condicional detectada (>5 ramas)".to_owned(),
            "✅ RECOMENDACIÓN: Materializar como Tabla de Dimensión (Lookup Table)".to_owned(),
        ];
        result.manual_steps = vec![
            "1. Crear tabla en BD con todas las combinaciones posibles".to_owned(),
            "2. Usar LOOKUPVALUE en DAX para mapear".to_owned(),
            "3. Beneficio: Mantenimiento centralizado, mejor rendimiento".to_owned(),
        ];
        result.guide = Some(EXPERT_IF_GUIDE.to_owned());
        result.translation_status = "manual".to_owned();
        return Ok(result);
    }

    if RE_SUGGEST_LOD.is_match(&formula_upper) {
        result.complexity = "hard".to_owned();
        result
            .notes
            .push("LOD expressions require CALCULATE with context modifiers in DAX".to_owned());
        result.guide = Some(LOD_FIXED_GUIDE.to_owned());
        result.manual_steps = vec![
            "Identify the grouping dimension(s) in the FIXED clause".to_owned(),
            "Use CALCULATE with ALLEXCEPT for similar behavior".to_owned(),
            "Test with sample data to verify results match".to_owned(),
        ];
        result.dax_suggestion = convert_simple_lod(py_trim(tableau_formula), "Table");
        result.translation_status = if result.dax_suggestion.is_some() {
            "supported".to_owned()
        } else {
            "manual".to_owned()
        };
        return Ok(result);
    }

    if [
        "RUNNING_", "WINDOW_", "INDEX()", "FIRST()", "LAST()", "LOOKUP(",
    ]
    .iter()
    .any(|kw| formula_upper.contains(kw))
    {
        result.complexity = "hard".to_owned();
        result
            .notes
            .push("Table calculations require careful context handling in DAX".to_owned());
        result.guide = Some(TABLE_CALC_GUIDE.to_owned());
        result.manual_steps = vec![
            "Understand the compute using (partitioning/addressing) in Tableau".to_owned(),
            "Recreate the logic using CALCULATE with FILTER/ALL".to_owned(),
            "Consider using RANKX for row-based calculations".to_owned(),
        ];
        result.translation_status = "manual".to_owned();
        return Ok(result);
    }

    let mut suggested = tableau_formula.to_owned();
    for (tableau_func, dax_func, upper_re, icase_re) in FUNC_MAP_SEARCH.iter() {
        work.tick()?;
        if upper_re.is_match(&formula_upper) {
            if dax_func.contains("---MANUAL---") {
                result.complexity = "medium".to_owned();
                result.notes.push(format!(
                    "Function {tableau_func} requires manual conversion"
                ));
            } else if dax_func.contains("===") {
                result.complexity = "hard".to_owned();
            } else {
                suggested = icase_re
                    .replace_all(&suggested, |_: &Captures| format!("{dax_func}("))
                    .into_owned();
            }
        }
    }

    suggested = RE_BRACKET_CAP
        .replace_all(&suggested, "Table[$1]")
        .into_owned();
    suggested = suggested
        .replace(" AND ", " && ")
        .replace(" OR ", " || ")
        .replace("<>", "!=");

    result.dax_suggestion = Some(suggested);

    if result.complexity == "easy" {
        if formula_upper.contains("IF ") || formula_upper.contains("CASE ") {
            result.complexity = "medium".to_owned();
        }
        if formula_upper.matches("IF").count() > 3 {
            result.complexity = "medium".to_owned();
            result
                .notes
                .push("Consider using SWITCH for multiple conditions".to_owned());
        }
    }

    Ok(result)
}

fn format_original_truncated(original: &Scalar, escapes: &HashMap<char, String>) -> Res<String> {
    match original {
        Scalar::Str(s) => {
            if s.chars().count() > 80 {
                let prefix: String = s.chars().take(80).collect();
                Ok(format!("**Tableau**: `{prefix}...`"))
            } else {
                Ok(format!("**Tableau**: `{s}`"))
            }
        }
        Scalar::List(items) => {
            if items.len() > 80 {
                let prefix = Scalar::List(items[..80].to_vec()).py_str(escapes)?;
                Ok(format!("**Tableau**: `{prefix}...`"))
            } else {
                Ok(format!("**Tableau**: `{}`", original.py_str(escapes)?))
            }
        }
        Scalar::Tuple(items) => {
            if items.len() > 80 {
                let prefix = Scalar::Tuple(items[..80].to_vec()).py_str(escapes)?;
                Ok(format!("**Tableau**: `{prefix}...`"))
            } else {
                Ok(format!("**Tableau**: `{}`", original.py_str(escapes)?))
            }
        }
        Scalar::Dict(_) | Scalar::Mapping(_) => Err(type_error("unhashable type: 'slice'")),
        _ => Err(type_error("object has no len()")),
    }
}

pub fn generate_dax_report(
    calculations: &[Scalar],
    escapes: &HashMap<char, String>,
    work: &mut Work,
) -> Res<String> {
    let mut lines: Vec<String> = Vec::new();
    lines.push("# Sugerencias de Conversión Tableau → DAX".to_owned());
    lines.push(String::new());

    let mut easy: Vec<&Scalar> = Vec::new();
    let mut medium: Vec<&Scalar> = Vec::new();
    let mut hard: Vec<&Scalar> = Vec::new();

    for calc in calculations {
        work.tick()?;
        if calc.mapping_entries().is_none() {
            return Err(type_error("calculation entry must be a mapping"));
        }
        let Some(complexity) = calc.dict_get("complexity") else {
            return Err(key_error("complexity"));
        };
        if let Scalar::Str(s) = complexity {
            match s.as_str() {
                "easy" => easy.push(calc),
                "medium" => medium.push(calc),
                "hard" => hard.push(calc),
                _ => {}
            }
        }
    }

    lines.push(format!(
        "**Fácil**: {} | **Medio**: {} | **Difícil**: {}",
        easy.len(),
        medium.len(),
        hard.len()
    ));
    lines.push(String::new());

    if !easy.is_empty() {
        lines.push("## ✅ Conversiones Directas".to_owned());
        for calc in easy.iter().take(5) {
            work.tick()?;
            let name = match calc.dict_get("name") {
                Some(v) => v.py_str(escapes)?,
                None => "Calculation".to_owned(),
            };
            lines.push(format!("\n### {name}"));
            let Some(original) = calc.dict_get("original") else {
                return Err(key_error("original"));
            };
            lines.push(format_original_truncated(original, escapes)?);
            let Some(dax_suggestion) = calc.dict_get("dax_suggestion") else {
                return Err(key_error("dax_suggestion"));
            };
            lines.push(format!("**DAX**: `{}`", dax_suggestion.py_str(escapes)?));
        }
    }

    if !hard.is_empty() {
        lines.push("\n## ⚠️ Requieren Atención Manual".to_owned());
        for calc in hard.iter().take(3) {
            work.tick()?;
            let name = match calc.dict_get("name") {
                Some(v) => v.py_str(escapes)?,
                None => "Calculation".to_owned(),
            };
            lines.push(format!("\n### {name}"));
            let Some(complexity) = calc.dict_get("complexity") else {
                return Err(key_error("complexity"));
            };
            lines.push(format!("**Complejidad**: {}", complexity.py_str(escapes)?));
            if let Some(notes) = calc.dict_get("notes") {
                match notes {
                    Scalar::List(items) | Scalar::Tuple(items) => {
                        for note in items {
                            work.tick()?;
                            lines.push(format!("- {}", note.py_str(escapes)?));
                        }
                    }
                    Scalar::Str(s) => {
                        for ch in s.chars() {
                            work.tick()?;
                            lines.push(format!("- {ch}"));
                        }
                    }
                    Scalar::Dict(entries) | Scalar::Mapping(entries) => {
                        for (k, _) in entries {
                            work.tick()?;
                            lines.push(format!("- {}", k.py_str(escapes)?));
                        }
                    }
                    _ => return Err(type_error("notes is not iterable")),
                }
            }
            if let Some(guide) = calc.dict_get("guide")
                && guide.is_truthy()
            {
                match guide {
                    Scalar::Str(s) => lines.push(s.clone()),
                    _ => return Err(type_error("sequence item: expected str instance")),
                }
            }
        }
    }

    Ok(lines.join("\n"))
}
