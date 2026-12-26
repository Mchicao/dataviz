use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

use chrono::{Datelike, NaiveDate};
use serde_json::{Map, Value, json};

use crate::cli::{Arg, Failure, Outcome, Parser, REPORT_ARG, Streams};
use crate::fs_util::{check_no_linked_ancestors, read_bounded_bytes, sha256_lower_hex};
use crate::migration_run::{parse_json, read_json, write_json};

const ARGS: &[Arg] = &[
    Arg::value(
        &["--corpus-dir"],
        "Directory of payload.json, query_context.json and summary.json cases.",
    ),
    Arg::value(
        &["--demos-dir"],
        "Root for resolving demo source fingerprints.",
    ),
    REPORT_ARG,
];
const REL: f64 = 1e-9;
const ABS: f64 = 1e-8;
const INTEGER_LIMIT: f64 = 18_446_744_073_709_551_616.0;
type Check<T> = Result<T, &'static str>;
type Groups<'a> = BTreeMap<Vec<String>, Vec<&'a Value>>;

fn items<'a>(v: &'a Value, key: &str) -> Check<&'a [Value]> {
    match v.get(key) {
        None => Ok(&[]),
        Some(Value::Array(items)) => Ok(items),
        _ => Err("malformed query list"),
    }
}

fn owned(expr: &Value, source: &str) -> bool {
    expr["entity"].is_null() || expr["entity"] == "" || expr["entity"] == source
}

fn direct<'a>(expr: &'a Value, source: &str, rows: &[Value]) -> Option<&'a str> {
    let name = expr["name"].as_str()?;
    (expr["kind"] == "field_ref"
        && owned(expr, source)
        && rows.first().is_none_or(|r| r.get(name).is_some()))
    .then_some(name)
}

fn whole(value: &Value) -> Option<i128> {
    value
        .as_i64()
        .map(i128::from)
        .or_else(|| value.as_u64().map(i128::from))
        .or_else(|| {
            value
                .as_f64()
                .filter(|n| n.fract() == 0.0 && n.abs() < INTEGER_LIMIT)
                .map(|n| n as i128)
        })
}

fn same_value(a: &Value, b: &Value) -> bool {
    a == b
        || match (whole(a), whole(b)) {
            (Some(a), Some(b)) => a == b,
            (None, None) => a.as_f64().is_some_and(|n| b.as_f64() == Some(n)),
            _ => false,
        }
}

fn filtered<'a>(q: &Value, source: &str, rows: &'a [Value]) -> Check<Vec<&'a Value>> {
    let mut selected: Vec<_> = rows.iter().collect();
    for predicate in items(q, "filters")? {
        let field =
            direct(&predicate["expression"], source, rows).ok_or("computed or related filter")?;
        let values = items(predicate, "values")?;
        let op = predicate["op"].as_str().ok_or("missing filter op")?;
        match op {
            "eq" | "ne" | "neq" if values.len() == 1 => {}
            "in" | "not_in" if !values.is_empty() => {}
            "is_null" | "is_not_null" if values.is_empty() => {}
            _ => return Err("unsupported or malformed filter"),
        }
        if selected.iter().any(|r| r.get(field).is_none()) {
            return Err("missing filter field");
        }
        selected.retain(|r| match op {
            "eq" | "in" => values.iter().any(|v| same_value(v, &r[field])),
            "ne" | "neq" | "not_in" => !values.iter().any(|v| same_value(v, &r[field])),
            _ => r[field].is_null() == (op == "is_null"),
        });
    }
    Ok(selected)
}

fn aggregate(expr: &Value, rows: &[&Value], source: &str) -> Option<Option<f64>> {
    if !owned(expr, source) || expr["distinct"] == true {
        return None;
    }
    let children = items(expr, "children").ok()?;
    match (expr["kind"].as_str()?, children) {
        ("literal", []) if expr.get("value")?.is_null() => Some(None),
        ("literal", []) => Some(Some(expr["value"].as_f64()?)),
        ("conditional", [condition, yes, no]) => {
            let cond = aggregate(condition, rows, source)??;
            aggregate(if cond == 0.0 { no } else { yes }, rows, source)
        }
        ("binary", [left, right]) => {
            let a = aggregate(left, rows, source)?;
            let b = aggregate(right, rows, source)?;
            if expr["op"] == "eq" {
                return Some(Some(if a == b { 1.0 } else { 0.0 }));
            }
            let (Some(a), Some(b)) = (a, b) else {
                return Some(None);
            };
            let value = match expr["op"].as_str()? {
                "add" => a + b,
                "sub" => a - b,
                "mul" => a * b,
                "div" if b != 0.0 => a / b,
                _ => return None,
            };
            value.is_finite().then_some(Some(value))
        }
        ("agg", [child]) if owned(child, source) => {
            let op = expr["name"].as_str()?;
            if !matches!(
                op,
                "sum" | "min" | "max" | "count" | "count_distinct" | "avg"
            ) {
                return None;
            }
            let field = match child["kind"].as_str()? {
                "field_ref" | "measure_ref" => Some(child["name"].as_str()?),
                "literal" => None,
                _ => return None,
            };
            let mut count = 0usize;
            let mut distinct = BTreeSet::new();
            let mut result = 0.0_f64;
            for r in rows {
                let value = match field {
                    Some(name) => r.get(name)?,
                    None => child.get("value")?,
                };
                if value.is_null() {
                    continue;
                }
                count += 1;
                if op == "count_distinct" {
                    if value.is_object() || value.is_array() {
                        return None;
                    }
                    let key = if let Some(n) = value.as_f64() {
                        if n.abs() >= 9_007_199_254_740_992.0 {
                            return None;
                        }
                        if n == 0.0 {
                            "0".to_owned()
                        } else {
                            n.to_string()
                        }
                    } else {
                        value.to_string()
                    };
                    distinct.insert(key);
                    continue;
                }
                if op == "count" {
                    continue;
                }
                let x = value.as_f64()?;
                if x.abs() >= 9_007_199_254_740_992.0 {
                    return None;
                }
                result = match op {
                    "min" if count > 1 => result.min(x),
                    "max" if count > 1 => result.max(x),
                    "min" | "max" => x,
                    _ => result + x,
                };
            }
            let value = match op {
                "count" => count as f64,
                "count_distinct" => distinct.len() as f64,
                _ if count == 0 => return Some(None),
                "avg" => result / count as f64,
                _ => result,
            };
            value.is_finite().then_some(Some(value))
        }
        _ => None,
    }
}

fn key(value: &Value, period: Option<&str>) -> Check<String> {
    if value.is_object() || value.is_array() {
        return Err("non-scalar grouping key");
    }
    if let Some(raw) = value.as_str()
        && let Some(day) = raw.get(..10)
        && let Ok(date) = NaiveDate::parse_from_str(day, "%Y-%m-%d")
    {
        return Ok(match period {
            Some("month") => format!("\"{:04}-{:02}-01\"", date.year(), date.month()),
            Some("year") => format!("\"{:04}-01-01\"", date.year()),
            _ if matches!(
                raw.get(10..),
                Some(" 00:00:00" | "T00:00:00" | "T00:00:00Z")
            ) =>
            {
                format!("\"{day}\"")
            }
            _ => value.to_string(),
        });
    }
    if period.is_some() {
        return Err("invalid forecast date");
    }
    Ok(match (whole(value), value.as_f64()) {
        (Some(n), _) => n.to_string(),
        (None, Some(n)) => n.to_string(),
        _ => value.to_string(),
    })
}

fn role(visual: &Value, alias: &str, inline: bool) -> String {
    let measure = format!("measure:{alias}");
    let field = format!("field:{alias}");
    let used = |reference: &str| {
        visual["data_roles"].as_object().is_some_and(|roles| {
            roles.values().any(|v| {
                v == reference
                    || v.as_array()
                        .is_some_and(|list| list.iter().any(|item| item == reference))
            })
        })
    };
    if inline && !used(&measure) && used(&field) {
        field
    } else {
        measure
    }
}

fn mismatch(reason: &str) -> Value {
    json!({"status":"failed","differences":[reason],"checked_values":0})
}

fn compare(visual: &Value, actual: &Value, datasets: &Value, metrics: &Value) -> Check<Value> {
    let q = &visual["query"];
    let source = q["from_datasource"].as_str().ok_or("no query")?;
    if !q["limit"].is_null()
        || q.get("offset").is_some_and(|v| !v.is_null() && v != 0)
        || !items(q, "selections")?.is_empty()
    {
        return Err("limited or interactive query");
    }
    if q.get("facts").is_some() {
        return Err("several fact tables");
    }
    let rows = datasets[source]["rows"]
        .as_array()
        .ok_or("dataset unavailable")?;
    if !rows.iter().all(Value::is_object) {
        return Err("invalid raw rows");
    }
    let select = items(q, "select")?;
    let mut fields = Vec::new();
    let mut keys = Vec::new();
    for group in items(q, "group_by")? {
        let field = direct(group, source, rows).ok_or("computed group_by")?;
        let mut aliases = select
            .iter()
            .filter(|s| direct(&s["expression"], source, rows) == Some(field))
            .filter_map(|s| s["alias"].as_str());
        let alias = aliases.next().unwrap_or(field);
        if aliases.next().is_some()
            || fields.contains(&field)
            || keys.contains(&format!("field:{alias}"))
        {
            return Err("ambiguous group alias");
        }
        fields.push(field);
        keys.push(format!("field:{alias}"));
    }
    let forecast = &visual["forecast"];
    let period = if forecast.is_null() {
        None
    } else {
        if fields.len() != 1
            || forecast["time_field"] != fields[0]
            || !matches!(forecast["period"].as_str(), Some("month" | "year"))
        {
            return Err("unsupported forecast grouping");
        }
        forecast["period"].as_str()
    };
    let mut grouped = Groups::new();
    if fields.is_empty() {
        grouped.insert(vec![], vec![]);
    }
    for row in filtered(q, source, rows)? {
        let group = fields
            .iter()
            .map(|field| key(row.get(*field).ok_or("missing grouping key")?, period))
            .collect::<Check<_>>()?;
        grouped.entry(group).or_default().push(row);
    }
    if period.is_some() {
        for _ in 0..forecast["ignore_last"]
            .as_u64()
            .unwrap_or_default()
            .min(grouped.len() as u64)
        {
            grouped.pop_last();
        }
    }
    let mut measures = Vec::new();
    let mut unsupported = Vec::new();
    for item in select {
        let expr = &item["expression"];
        if direct(expr, source, rows).is_some_and(|field| fields.contains(&field)) {
            continue;
        }
        let alias = item["alias"].as_str().ok_or("missing projection alias")?;
        let inline = expr["kind"] == "agg";
        let metric = if inline {
            expr
        } else if expr["kind"] == "measure_ref" && owned(expr, source) {
            let metric = &metrics[expr["name"].as_str().ok_or("unnamed measure")?];
            if !owned(metric, source) {
                unsupported.push(alias);
                continue;
            }
            &metric["expression"]
        } else {
            unsupported.push(alias);
            continue;
        };
        if aggregate(metric, &[], source).is_none()
            || grouped
                .values()
                .any(|group| aggregate(metric, group, source).is_none())
        {
            unsupported.push(alias);
            continue;
        }
        let reference = role(visual, alias, inline);
        if keys.contains(&reference) {
            return Err("duplicate role");
        }
        keys.push(reference);
        measures.push(metric);
    }
    if measures.is_empty() {
        return Err("no independently supported measure");
    }
    let mut columns = Vec::new();
    for name in &keys {
        let Some(column) = actual.get(name) else {
            return Ok(mismatch("missing result column"));
        };
        match column {
            Value::Array(values) => columns.push(values.as_slice()),
            _ if fields.is_empty() => columns.push(std::slice::from_ref(column)),
            _ => return Ok(mismatch("invalid column")),
        }
    }
    let count = columns[0].len();
    if columns.iter().any(|col| col.len() != count) {
        return Ok(mismatch("ragged result"));
    }
    let mut indexes = BTreeMap::new();
    for index in 0..count {
        let group = columns[..fields.len()]
            .iter()
            .map(|col| key(&col[index], None))
            .collect::<Check<Vec<_>>>()?;
        if indexes.insert(group, index).is_some() {
            return Ok(mismatch("duplicate group"));
        }
    }
    if period.is_none() && indexes.len() != grouped.len() {
        return Ok(mismatch("missing or extra groups"));
    }
    let mut differences = Vec::new();
    let mut checked = 0usize;
    for (group, rows) in &grouped {
        let Some(&index) = indexes.get(group) else {
            return Ok(mismatch("missing group"));
        };
        for (i, expr) in measures.iter().enumerate() {
            let value = &columns[fields.len() + i][index];
            let expected = aggregate(expr, rows, source).ok_or("unsupported calculation")?;
            let equal = match expected {
                Some(n) => value.as_f64().is_some_and(|actual| {
                    (actual - n).abs() <= ABS.max(REL * actual.abs().max(n.abs()))
                }),
                None => value.is_null(),
            };
            checked += 1;
            if !equal && differences.len() < 25 {
                differences.push(format!(
                    "{}: actual={value} expected={}",
                    keys[fields.len() + i],
                    json!(expected)
                ));
            }
        }
    }
    let status = if !differences.is_empty() {
        "failed"
    } else if !unsupported.is_empty() || period.is_some() || checked == 0 {
        "partial"
    } else {
        "passed"
    };
    let limitations = if period.is_some() {
        vec!["forecast estimates not independently evaluated"]
    } else {
        vec![]
    };
    Ok(
        json!({"status":status,"groups":grouped.len(),"checked_values":checked,"differences":differences,"unsupported_measures":unsupported,"limitations":limitations}),
    )
}

pub fn validate_visual(visual: &Value, actual: &Value, datasets: &Value, metrics: &Value) -> Value {
    let mut result = compare(visual, actual, datasets, metrics)
        .unwrap_or_else(|reason| json!({"status":"not_evaluable","blockers":[reason]}));
    result["visual"] = visual["name"].clone();
    result
}

pub(crate) fn evaluate(
    plan: &Value,
    results: &Value,
    model: &Value,
    datasets: &Value,
) -> Outcome<Vec<Value>> {
    let invalid = || Failure::new("Missing or ambiguous migration evidence");
    let mut metrics = Map::new();
    for metric in items(model, "metrics").map_err(|_| invalid())? {
        let name = metric["name"].as_str().ok_or_else(invalid)?;
        if metrics.insert(name.to_owned(), metric.clone()).is_some() {
            return Err(invalid());
        }
    }
    let metrics = Value::Object(metrics);
    let actual = results["visuals"].as_object().ok_or_else(invalid)?;
    let mut names = BTreeSet::new();
    let mut checks = Vec::new();
    for visual in plan["visuals"].as_array().ok_or_else(invalid)? {
        let name = visual["name"].as_str().ok_or_else(invalid)?;
        if !names.insert(name) {
            return Err(invalid());
        }
        let result = actual.get(name).ok_or_else(invalid)?;
        checks.push(if result["status"] == "data_unavailable" {
            json!({"visual":name,"status":"not_evaluable","blockers":["data unavailable"]})
        } else {
            validate_visual(visual, result, datasets, &metrics)
        });
    }
    if checks.is_empty() || actual.keys().any(|name| !names.contains(name.as_str())) {
        return Err(invalid());
    }
    Ok(checks)
}

fn counts(checks: &[Value], states: &[&str]) -> Value {
    Value::Object(
        states
            .iter()
            .map(|state| {
                (
                    state.to_string(),
                    json!(
                        checks
                            .iter()
                            .filter(|item| item["status"] == *state)
                            .count()
                    ),
                )
            })
            .collect(),
    )
}

fn case(dir: &Path, demos: &Path) -> Outcome<Value> {
    let load = |name: &str| read_bounded_bytes(&dir.join(name), 128 * 1024 * 1024, "Numeric input");
    let raw = load("payload.json")?;
    let payload = parse_json(&raw)?;
    let context_raw = load("query_context.json")?;
    let context = parse_json(&context_raw)?;
    let summary = read_json(&dir.join("summary.json"))?;
    let checks = evaluate(
        &payload["plan"],
        &payload["results"],
        &context["semantic_model"],
        &context["datasets"],
    )?;
    let totals = counts(&checks, &["passed", "partial", "failed", "not_evaluable"]);
    let status = if totals["failed"] != 0 {
        "failed"
    } else if totals["not_evaluable"] == checks.len() {
        "blocked"
    } else if totals["passed"] == checks.len() {
        "passed"
    } else {
        "partial"
    };
    let source_hash = summary["source"].as_str().and_then(|s| {
        let root = demos.canonicalize().ok()?;
        let path = root.parent()?.join(s).canonicalize().ok()?;
        if !path.starts_with(&root) {
            return None;
        }
        read_bounded_bytes(&path, 128 * 1024 * 1024, "Demo")
            .ok()
            .map(|bytes| sha256_lower_hex(&bytes))
    });
    let dataset_rows: Map<_, _> = context["datasets"]
        .as_object()
        .ok_or_else(|| Failure::new("Missing datasets"))?
        .iter()
        .map(|(name, v)| (name.clone(), json!(v["rows"].as_array().map(Vec::len))))
        .collect();
    Ok(
        json!({"status":status,"visuals":checks,"numeric_counts":totals,"source":summary["source"],"source_sha256":source_hash,"payload_sha256":sha256_lower_hex(&raw),"query_context_sha256":sha256_lower_hex(&context_raw),"dataset_rows":dataset_rows,"plan_schema":payload["plan"]["schema_version"],"results_schema":payload["results"]["schema_version"],"visual_count":checks.len(),"result_count":summary["result_count"],"nonempty_result_count":summary["nonempty_result_count"]}),
    )
}

pub fn run(args: &[String], streams: &mut Streams<'_>) -> Outcome {
    let m = Parser::new(
        "dataviz-tools validate-runtime-numeric",
        "Compare runtime projections to independent raw-row aggregates.",
        ARGS,
    )
    .parse(args)?;
    let root = Path::new(m.or("--corpus-dir", "output/dataviz_demo/corpus"));
    let demos = Path::new(m.or("--demos-dir", "Demos"));
    check_no_linked_ancestors(root, "Corpus")?;
    let mut cases = Vec::new();
    for entry in fs::read_dir(root)? {
        let path = entry?.path();
        check_no_linked_ancestors(&path, "Case")?;
        if path.is_dir() {
            let mut report = case(&path, demos).unwrap_or_else(
                |_| json!({"status":"blocked","blockers":["missing or invalid case evidence"]}),
            );
            report["case"] = json!(path.file_name().and_then(|s| s.to_str()));
            cases.push(report);
        }
    }
    cases.sort_by(|a, b| a["case"].as_str().cmp(&b["case"].as_str()));
    let counts = counts(&cases, &["passed", "partial", "failed", "blocked"]);
    let report = json!({"schema_version":"1.0.0","oracle":"independent-raw-row-aggregate-v2","tolerances":{"relative":REL,"absolute":ABS},"case_count":cases.len(),"counts":counts,"cases":cases});
    write_json(
        Path::new(m.or("--report", ".cache/test_runs/runtime-numeric.json")),
        &report,
    )?;
    writeln!(streams.out, "{counts}")?;
    Ok(u8::from(
        cases.is_empty() || counts["failed"] != 0 || counts["blocked"] != 0,
    ))
}
