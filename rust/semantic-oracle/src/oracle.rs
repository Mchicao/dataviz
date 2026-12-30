use std::collections::{HashMap, HashSet};

use regex::RegexBuilder;
use serde_json::{Map, Number, Value, json};

use crate::model::{DOCUMENT_LIMITS, Fail, JSON_POLICY, Res, array, object, reject, string};
use crate::pyrepr::{is_space, iterate, repr, str_repr, text, truthy};
use dataviz_json::parse_with;

const SCHEMA_ERROR: &str = "schemaVersion de oracle semántico no soportada";
const CATEGORIES: [(&str, &str); 3] = [
    ("calculatedMeasures", "measure"),
    ("filters", "filter"),
    ("groupings", "grouping"),
];

const MEASURE_PROPERTIES: [&str; 17] = [
    "annotation",
    "changedProperty",
    "dataCategory",
    "dataType",
    "description",
    "detailRowsDefinition",
    "displayFolder",
    "errorMessage",
    "extendedProperty",
    "formatString",
    "formatStringDefinition",
    "isHidden",
    "isSimpleMeasure",
    "kpi",
    "lineageTag",
    "sourceLineageTag",
    "state",
];

pub struct Measure {
    pub name: String,
    pub spec: Map<String, Value>,
    pub generated: Option<Map<String, Value>>,
    pub is_duplicated: bool,
    pub execution: Option<(String, String)>,
    pub table: Option<String>,
}

pub struct Plan {
    pub oracle: Map<String, Value>,
    pub schema_version: i64,
    pub measures: Vec<Measure>,
    pub dax_tables: Vec<String>,
}

fn document(source: &str, reason: &'static str) -> Res<Value> {
    parse_with(source.as_bytes(), &DOCUMENT_LIMITS, &JSON_POLICY).map_err(|_| Fail::Reject(reason))
}

fn schema_version(value: Option<&Value>) -> Res<i64> {
    let version = match value {
        Some(Value::Bool(true)) => Some(1),
        Some(Value::Number(number)) => number_version(number),
        Some(Value::Array(_) | Value::Object(_)) => return reject("schema_unhashable"),
        _ => None,
    };
    version.ok_or_else(|| Fail::Oracle("ValueError", SCHEMA_ERROR.to_owned()))
}

fn number_version(number: &Number) -> Option<i64> {
    let version = number.as_f64()?;
    [1, 2, 3]
        .into_iter()
        .find(|candidate| *candidate as f64 == version)
}

fn manifest_index(source: &str) -> Res<(Map<String, Value>, HashSet<String>)> {
    let manifest = document(source, "manifest_json")?;
    let mut index = Map::new();
    let mut duplicated = HashSet::new();
    for item in array(&manifest, "manifest_not_list")? {
        let entry = object(item, "manifest_item_not_object")?;
        let name = entry
            .get("name")
            .ok_or_else(|| Fail::Oracle("KeyError", "name".to_owned()))?;
        let name = text(name);
        if index.insert(name.clone(), item.clone()).is_some() {
            duplicated.insert(name);
        }
    }
    Ok((index, duplicated))
}

fn field(map: &Map<String, Value>, key: &str, reason: &'static str) -> Res<String> {
    map.get(key).map(text).ok_or(Fail::Reject(reason))
}

pub fn plan(oracle_source: &str, manifest_source: Option<&str>) -> Res<Plan> {
    let oracle = document(oracle_source, "oracle_json")?;
    let oracle = object(&oracle, "oracle_not_object")?.clone();
    let schema_version = schema_version(oracle.get("schemaVersion"))?;
    let mut plan = Plan {
        oracle,
        schema_version,
        measures: Vec::new(),
        dax_tables: Vec::new(),
    };
    let Some(manifest_source) = manifest_source else {
        return Ok(plan);
    };
    let (index, duplicated) = manifest_index(manifest_source)?;
    let declared = match plan.oracle.get("measures") {
        None => Vec::new(),
        Some(value) => array(value, "measures_not_list")?.clone(),
    };
    for item in declared {
        let spec = object(&item, "measure_not_object")?.clone();
        let name = field(&spec, "name", "measure_name_missing")?;
        if !spec.contains_key("expected") {
            return reject("measure_expected_missing");
        }
        let generated = index.get(&name).and_then(Value::as_object).cloned();
        let mut execution = None;
        let mut table = None;
        if let Some(entry) = &generated {
            if entry.get("status").and_then(Value::as_str) == Some("supported") {
                execution = Some((
                    field(entry, "function", "manifest_function_missing")?,
                    field(&spec, "csv", "measure_csv_missing")?,
                ));
            }
            if spec.get("expectedDax").is_some_and(truthy) {
                let name = field(entry, "table", "manifest_table_missing")?;
                if !plan.dax_tables.contains(&name) {
                    plan.dax_tables.push(name.clone());
                }
                table = Some(name);
            }
        }
        plan.measures.push(Measure {
            is_duplicated: duplicated.contains(&name),
            name,
            spec,
            generated,
            execution,
            table,
        });
    }
    Ok(plan)
}

pub fn plan_response(plan: &Plan) -> Value {
    let executions: Vec<Value> = plan
        .measures
        .iter()
        .map(|measure| match &measure.execution {
            Some((function, csv)) => json!({"function": function, "csv": csv}),
            None => Value::Null,
        })
        .collect();
    json!({
        "schemaVersion": plan.schema_version,
        "names": plan.measures.iter().map(|measure| measure.name.clone()).collect::<Vec<_>>(),
        "measures": plan.measures.iter().map(|measure| Value::Object(measure.spec.clone())).collect::<Vec<_>>(),
        "executions": executions,
        "daxTables": plan.dax_tables,
    })
}

fn strings(value: &Value, reason: &'static str) -> Res<Vec<String>> {
    array(value, reason)?
        .iter()
        .map(|item| string(item, reason).map(str::to_owned))
        .collect()
}

fn indent_width(line: &str) -> usize {
    line.chars().take_while(|ch| is_space(*ch)).count()
}

fn is_blank(line: &str) -> bool {
    line.chars().all(is_space)
}

fn is_measure_property(line: &str) -> bool {
    let word = line
        .trim_start_matches(is_space)
        .split(|ch: char| is_space(ch) || ch == ':' || ch == '=')
        .next()
        .unwrap_or_default();
    MEASURE_PROPERTIES.contains(&word)
}

fn fenced_expression<'a>(first: &'a str, lines: impl Iterator<Item = &'a str>) -> Option<String> {
    let mut body = Vec::new();
    for line in std::iter::once(first).chain(lines) {
        let line = line.trim_end_matches(is_space);
        if let Some(last) = line.strip_suffix("```") {
            body.push(last);
            return Some(body.join("\n"));
        }
        body.push(line);
    }
    None
}

fn plain_expression<'a>(
    first: &'a str,
    lines: impl Iterator<Item = &'a str>,
    base: usize,
) -> String {
    let children: Vec<&str> = lines
        .map(|line| line.trim_end_matches(is_space))
        .take_while(|line| line.is_empty() || indent_width(line) > base)
        .collect();
    let depth = children
        .iter()
        .filter(|line| !line.is_empty())
        .map(|line| indent_width(line))
        .min()
        .unwrap_or_default();
    let mut body = vec![first];
    body.extend(
        children
            .into_iter()
            .take_while(|line| indent_width(line) != depth || !is_measure_property(line)),
    );
    body.join("\n")
}

fn measure_expression(indent: &str, rest: &str) -> Option<String> {
    let mut lines = rest.split('\n');
    let first = lines.next().unwrap_or_default().trim_matches(is_space);
    let expression = if let Some(opened) = first.strip_prefix("```") {
        fenced_expression(opened, lines)?
    } else {
        let base = indent_width(indent.rsplit('\n').next().unwrap_or_default());
        plain_expression(first, lines, base)
    };
    (!is_blank(&expression)).then(|| expression.trim_matches(is_space).to_owned())
}

fn read_dax(name: &str, files: &[&str]) -> Res<Option<String>> {
    let quoted = regex::escape(name);
    let space = r"[\s\x1c-\x1f]";
    let pattern =
        format!("(?m)^({space}*)measure{space}+(?:'{quoted}'|\"{quoted}\"|{quoted}){space}*=");
    let regex = RegexBuilder::new(&pattern)
        .build()
        .map_err(|_| Fail::Reject("measure_regex"))?;
    for file in files {
        let expression = regex.captures(file).and_then(|captures| {
            let whole = captures.get(0)?;
            measure_expression(captures.get(1)?.as_str(), &file[whole.end()..])
        });
        if expression.is_some() {
            return Ok(expression);
        }
    }
    Ok(None)
}

fn needs_gap(left: char, right: char) -> bool {
    let is_word =
        |ch: char| !ch.is_ascii() || ch.is_ascii_alphanumeric() || matches!(ch, '_' | '.');
    (is_word(left) && is_word(right))
        || matches!(
            (left, right),
            ('<', '=' | '>')
                | ('>' | '=', '=')
                | ('&', '&')
                | ('|', '|')
                | ('-', '-')
                | ('/', '/' | '*')
                | ('"', '"')
                | ('\'', '\'')
        )
}

fn comment_end(chars: &[char], start: usize) -> Option<usize> {
    let rest = &chars[start..];
    match rest {
        ['/', '/', ..] | ['-', '-', ..] => Some(
            rest.iter()
                .position(|ch| matches!(ch, '\n' | '\r'))
                .map_or(chars.len(), |length| start + length),
        ),
        ['/', '*', body @ ..] => Some(
            body.windows(2)
                .position(|pair| pair == ['*', '/'])
                .map_or(chars.len(), |length| start + length + 4),
        ),
        _ => None,
    }
}

fn canonical_dax(value: &str) -> String {
    let chars: Vec<char> = value.chars().collect();
    let mut out = String::new();
    let mut has_gap = false;
    let mut at = 0;
    while let Some(&ch) = chars.get(at) {
        if is_space(ch) {
            has_gap = true;
            at += 1;
            continue;
        }
        if let Some(end) = comment_end(&chars, at) {
            has_gap = true;
            at = end;
            continue;
        }
        if has_gap
            && out
                .chars()
                .next_back()
                .is_some_and(|last| needs_gap(last, ch))
        {
            out.push(' ');
        }
        has_gap = false;
        out.push(ch);
        at += 1;
        let close = match ch {
            '"' | '\'' => ch,
            '[' => ']',
            _ => continue,
        };
        while let Some(&inner) = chars.get(at) {
            out.push(inner);
            at += 1;
            if inner == close {
                if chars.get(at) != Some(&close) {
                    break;
                }
                out.push(close);
                at += 1;
            }
        }
    }
    out
}

struct ContextEntry {
    kinds: [bool; 3],
    failed: bool,
}

fn context_kinds(declaration: &Map<String, Value>) -> [bool; 3] {
    let has = |key: &str| declaration.get(key).is_some_and(truthy);
    [has("groupBy"), has("filters"), has("selections")]
}

fn kind_flag(entry: &ContextEntry, kind: &str) -> bool {
    match kind {
        "grouping" => entry.kinds[0],
        "filter" => entry.kinds[1],
        _ => entry.kinds[2],
    }
}

fn execution_errors(
    measure: &Measure,
    execution: &Map<String, Value>,
    index: &mut HashMap<String, ContextEntry>,
) -> Res<Vec<String>> {
    let mut errors = strings(
        execution.get("errors").unwrap_or(&Value::Null),
        "bad_execution_errors",
    )?;
    let declared = match measure.spec.get("contexts") {
        None => Vec::new(),
        Some(value) => iterate(value).ok_or(Fail::Reject("contexts_not_iterable"))?,
    };
    let reported = array(
        execution.get("contexts").unwrap_or(&Value::Null),
        "bad_execution_contexts",
    )?;
    if declared.len() != reported.len() || execution.len() != 2 {
        return reject("execution_shape");
    }
    for (declaration, report) in declared.iter().zip(reported) {
        let declaration = object(declaration, "context_not_object")?;
        let report = object(report, "bad_execution_context")?;
        if report.len() != 2 {
            return reject("bad_execution_context");
        }
        let context_name = string(
            report.get("name").unwrap_or(&Value::Null),
            "bad_execution_context",
        )?;
        let context_errors = strings(
            report.get("errors").unwrap_or(&Value::Null),
            "bad_execution_context",
        )?;
        if declaration
            .get("name")
            .is_some_and(|name| text(name) != context_name)
        {
            return reject("bad_execution_context");
        }
        let entry = index
            .entry(context_name.to_owned())
            .or_insert(ContextEntry {
                kinds: [false; 3],
                failed: false,
            });
        for (known, declared) in entry.kinds.iter_mut().zip(context_kinds(declaration)) {
            *known |= declared;
        }
        entry.failed |= !context_errors.is_empty();
        errors.extend(
            context_errors
                .iter()
                .map(|error| format!("contexto {context_name}: {error}")),
        );
    }
    Ok(errors)
}

pub struct ReportInput<'a> {
    pub executions: &'a [Value],
    pub tables: &'a [Value],
    pub files: Vec<&'a str>,
    pub oracle_path: &'a str,
    pub migration_root: &'a str,
}

pub fn report(plan: &Plan, input: &ReportInput<'_>) -> Res<Value> {
    if input.executions.len() != plan.measures.len() || input.tables.len() != plan.dax_tables.len()
    {
        return reject("report_shape");
    }
    let mut candidates: HashMap<&str, Vec<&str>> = HashMap::new();
    for (table, indices) in plan.dax_tables.iter().zip(input.tables) {
        let mut texts = Vec::new();
        for index in array(indices, "bad_table_candidates")? {
            let position = index
                .as_u64()
                .and_then(|value| usize::try_from(value).ok())
                .filter(|value| *value < input.files.len())
                .ok_or(Fail::Reject("bad_table_candidates"))?;
            texts.push(input.files[position]);
        }
        candidates.insert(table.as_str(), texts);
    }
    let mut measures = Map::new();
    let mut reported: HashMap<&str, Vec<String>> = HashMap::new();
    let mut index: HashMap<String, ContextEntry> = HashMap::new();
    for (measure, execution) in plan.measures.iter().zip(input.executions) {
        let mut errors = Vec::new();
        match (&measure.generated, &measure.execution, execution) {
            (None, None, Value::Null) => {
                errors.push("medida ausente en el manifiesto generado".to_owned());
            }
            (Some(entry), None, Value::Null) => {
                let reason = entry.get("reason").map(text).unwrap_or_default();
                errors.push(format!("medida no ejecutable: {reason}"));
            }
            (Some(_), Some(_), Value::Object(execution)) => {
                errors.extend(execution_errors(measure, execution, &mut index)?);
            }
            _ => return reject("execution_mismatch"),
        }
        if measure.is_duplicated {
            errors.push("medida duplicada en el manifiesto generado".to_owned());
        }
        let mut dax = Value::Null;
        if let Some(table) = &measure.table {
            let files = candidates.get(table.as_str()).cloned().unwrap_or_default();
            let expected = measure.spec.get("expectedDax").unwrap_or(&Value::Null);
            match read_dax(&measure.name, &files)? {
                None => errors.push("medida ausente en TMDL".to_owned()),
                Some(actual) => {
                    if canonical_dax(&actual) != canonical_dax(&text(expected)) {
                        errors.push(format!(
                            "DAX esperado={} actual={}",
                            repr(expected),
                            str_repr(&actual)
                        ));
                    }
                    dax = Value::String(actual);
                }
            }
        }
        let known = reported.entry(measure.name.as_str()).or_default();
        known.retain(|error| !errors.contains(error));
        known.append(&mut errors);
        measures.insert(
            measure.name.clone(),
            json!({
                "actual": null,
                "expected": measure.spec.get("expected").cloned().unwrap_or(Value::Null),
                "dax": dax,
                "contexts": {},
                "errors": known,
            }),
        );
    }
    let (coverage, gaps) = visual_coverage(&plan.oracle, &measures, &index)?;
    let success = !measures.is_empty()
        && measures.values().all(|report| {
            report
                .get("errors")
                .and_then(Value::as_array)
                .is_some_and(Vec::is_empty)
        })
        && gaps.is_empty();
    Ok(json!({
        "schemaVersion": plan.schema_version,
        "oracle": input.oracle_path,
        "migrationRoot": input.migration_root,
        "success": success,
        "measures": measures,
        "visualCoverage": coverage,
        "visualCoverageGaps": gaps,
    }))
}

fn visual_coverage(
    oracle: &Map<String, Value>,
    measures: &Map<String, Value>,
    index: &HashMap<String, ContextEntry>,
) -> Res<(Map<String, Value>, Vec<Value>)> {
    let mut coverage = Map::new();
    let mut seen: HashMap<String, u64> = HashMap::new();
    let mut gaps = Vec::new();
    let visuals = oracle.get("visuals").unwrap_or(&Value::Null);
    if !truthy(visuals) {
        return Ok((coverage, gaps));
    }
    for visual in array(visuals, "visuals_not_list")? {
        let visual = object(visual, "visual_not_object")?;
        let label = [visual.get("worksheet"), visual.get("name")]
            .into_iter()
            .flatten()
            .find(|value| truthy(value))
            .map(text)
            .unwrap_or_default();
        let mut entry = Map::new();
        entry.insert("worksheet".to_owned(), json!(label));
        let mut complete = true;
        for (category, kind) in CATEGORIES {
            let refs = match visual.get(category) {
                None => Vec::new(),
                Some(value) => iterate(value).ok_or(Fail::Reject("refs_not_iterable"))?,
            };
            let names: Vec<String> = refs.iter().map(text).collect();
            let mut missing = Vec::new();
            let mut ok = false;
            for name in &names {
                let healthy = if kind == "measure" {
                    measures
                        .get(name)
                        .and_then(|report| report.get("errors"))
                        .and_then(Value::as_array)
                        .is_some_and(Vec::is_empty)
                } else {
                    index
                        .get(name)
                        .is_some_and(|entry| kind_flag(entry, kind) && !entry.failed)
                };
                if healthy {
                    ok = true;
                } else {
                    missing.push(name.clone());
                }
            }
            let covered = !names.is_empty() && ok && missing.is_empty();
            if !covered {
                complete = false;
                gaps.push(json!({"worksheet": label, "category": category}));
            }
            entry.insert(
                category.to_owned(),
                json!({"covered": covered, "references": names, "missing": missing}),
            );
        }
        entry.insert("complete".to_owned(), json!(complete));
        let mut key = label.clone();
        let count = seen.entry(label.clone()).or_insert(0_u64);
        *count += 1;
        while coverage.contains_key(&key) {
            *count += u64::from(key != label);
            key = format!("{label} ({count})");
        }
        coverage.insert(key, Value::Object(entry));
    }
    Ok((coverage, gaps))
}
