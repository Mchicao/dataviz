use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;

use chrono::{Local, Utc};
use dataviz_semantic_authoring::value::py_str;
use serde_json::{Map, Value, json};

use crate::cli::{Arg, Failure, Outcome, Parser, Streams};
use crate::dax_common::{
    MAX_DAX_FILE_BYTES, build_pending_dax_report, compare_dax_corpus, discover_case_surrogates,
    evaluate_web_numeric_corpus, executable_demo_payloads, extract_visual_oracles,
    generate_dax_queries, read_json_file,
};
use crate::engine::call_engine;
use crate::fs_util::{
    decode_utf8_strip_bom, json_pretty, read_bounded_bytes, sha256_lower_hex, write_text_file,
};

const PENDING_REASON: &str = "dax execution channel pending";
const MISSING_TRACE_ROW: &str = "missing trace row";
const AMBIGUOUS_REASON: &str = "ambiguous measure values for visual";
const DEFAULT_WEB_ORACLE_REPORT: &str =
    "output/validation/dataviz_g0_20260829/numeric/numeric_web_oracle_20260829.json";
const DEFAULT_DAX_PENDING_REPORT: &str =
    "output/validation/dataviz_g0_20260829/numeric/dax_queries_pending_operator_20260829.json";

const QUERIES_ARGS: &[Arg] = &[
    Arg::value(&["--render-plan"], "RenderPlan canonical JSON.").required(),
    Arg::value(&["--semantic-ir"], "SemanticModel canonical JSON.").required(),
    Arg::value(
        &["--pbip-root"],
        "Optional PBIP root directory to discover case surrogates.",
    ),
    Arg::value(&["--out"], "Optional output JSON file path."),
];

const REPORT_ARGS: &[Arg] = &[
    Arg::value(&["--render-plan"], "RenderPlan canonical JSON.").required(),
    Arg::value(&["--semantic-ir"], "SemanticModel canonical JSON.").required(),
    Arg::value(&["--out"], "Output report JSON path.").required(),
];

const NUMERIC_ARGS: &[Arg] = &[
    Arg::value(&["--trace"], "Execution trace JSONL path."),
    Arg::value(&["--report"], "Output numeric validation report JSON path."),
    Arg::value(&["--render-plan"], "RenderPlan canonical JSON."),
    Arg::value(&["--semantic-ir"], "SemanticModel canonical JSON."),
    Arg::value(
        &["--g0-inventory"],
        "G0-CORPUS inventory JSON: runs the web oracle and generates pending DAX queries.",
    ),
    Arg::value(
        &["--web-oracle-report"],
        "Output path for web numeric oracle report.",
    ),
    Arg::value(
        &["--dax-pending-report"],
        "Output path for pending DAX queries report.",
    ),
];

const TABLE_ARGS: &[Arg] = &[
    Arg::value(&["--case-id"], "Case identifier.").required(),
    Arg::value(&["--payload"], "Runtime payload JSON path.").required(),
    Arg::value(&["--trace"], "Tabular DAX execution trace JSONL path.").required(),
    Arg::value(&["--report"], "Output tabular validation report JSON path.").required(),
    Arg::value(
        &["--web-oracle"],
        "Optional independent web oracle JSON path.",
    ),
    Arg::value(
        &["--query-context"],
        "Optional query_context.json path containing semantic_model.",
    ),
    Arg::value(
        &["--pbip-root"],
        "Optional PBIP root directory for case surrogates.",
    ),
];

pub fn run_queries(args: &[String], streams: &mut Streams<'_>) -> Outcome {
    let parser = Parser::new(
        "dataviz-tools dax-queries",
        "Generate DAX validation queries from RenderPlan and SemanticModel.",
        QUERIES_ARGS,
    );
    let matches = parser.parse(args)?;
    let plan = read_json_file(
        Path::new(matches.text("--render-plan")),
        MAX_DAX_FILE_BYTES,
        "DAX queries",
    )?;
    let model = read_json_file(
        Path::new(matches.text("--semantic-ir")),
        MAX_DAX_FILE_BYTES,
        "DAX queries",
    )?;
    let surrogates = match matches.get("--pbip-root") {
        Some(path) => discover_case_surrogates(Path::new(path))?,
        None => HashMap::new(),
    };
    let queries = generate_dax_queries(&plan, &model, &surrogates)?;
    let rendered = json_pretty(&Value::Array(queries))?;
    if let Some(out_path) = matches.get("--out") {
        write_text_file(Path::new(out_path), &format!("{rendered}\n"))?;
    }
    writeln!(streams.out, "{rendered}")?;
    Ok(0)
}

pub fn run_report(args: &[String], streams: &mut Streams<'_>) -> Outcome {
    let parser = Parser::new(
        "dataviz-tools dax-report",
        "Generate the numeric DAX validation report (oracle -> queries -> comparison).",
        REPORT_ARGS,
    );
    let matches = parser.parse(args)?;
    let plan = read_json_file(
        Path::new(matches.text("--render-plan")),
        MAX_DAX_FILE_BYTES,
        "DAX report",
    )?;
    let model = read_json_file(
        Path::new(matches.text("--semantic-ir")),
        MAX_DAX_FILE_BYTES,
        "DAX report",
    )?;
    let oracles = extract_visual_oracles(&plan, &model)?;
    let queries = generate_dax_queries(&plan, &model, &HashMap::new())?;
    let oracle_inputs: Vec<Value> = oracles
        .iter()
        .map(|oracle| {
            json!({
                "visual_id": oracle.get("visual_id").cloned().unwrap_or(Value::Null),
                "measure": oracle.get("measure").cloned().unwrap_or(Value::Null),
                "expected_value": oracle.get("expected_value").cloned().unwrap_or(Value::Null),
                "tolerance": oracle.get("tolerance").cloned().unwrap_or_else(|| json!(0.001)),
            })
        })
        .collect();
    let query_inputs: Vec<Value> = queries
        .iter()
        .map(|query| {
            json!({
                "visual_id": query.get("visual_id").cloned().unwrap_or(Value::Null),
                "measure": query.get("measure").cloned().unwrap_or(Value::Null),
            })
        })
        .collect();
    let compared = compare_dax_corpus(&oracle_inputs, &query_inputs, &Map::new())?;
    let comparisons: Vec<Value> = compared
        .into_iter()
        .map(|item| {
            json!({
                "visual_id": item.get("visual_id").cloned().unwrap_or(Value::Null),
                "measure": item.get("measure").cloned().unwrap_or(Value::Null),
                "status": item.get("status").cloned().unwrap_or(Value::Null),
                "detail": item.get("detail").cloned().unwrap_or(Value::Null),
                "reason": PENDING_REASON,
            })
        })
        .collect();
    let report = json!({
        "generated_at": Utc::now().to_rfc3339(),
        "oracles": oracles.len(),
        "queries": queries.len(),
        "comparisons": comparisons,
        "pending_execution": true,
    });
    let out_path = Path::new(matches.text("--out"));
    let rendered = json_pretty(&report)?;
    write_text_file(out_path, &rendered)?;
    writeln!(
        streams.out,
        "DAX validation report written to {} (pending_execution=true)",
        out_path.display()
    )?;
    Ok(0)
}

struct ParsedNumericTrace {
    order: Vec<String>,
    rows_by_visual: HashMap<String, Value>,
    executed: Vec<Value>,
    input_errors: Vec<Value>,
    ambiguous: HashMap<String, String>,
}

fn parse_numeric_trace(trace_path: &Path) -> Outcome<ParsedNumericTrace> {
    let raw = read_bounded_bytes(trace_path, MAX_DAX_FILE_BYTES, "DAX trace")?;
    let text = decode_utf8_strip_bom(&raw, "DAX trace")?;
    let mut order: Vec<String> = Vec::new();
    let mut rows_by_visual: HashMap<String, Value> = HashMap::new();
    let mut ambiguous: HashMap<String, String> = HashMap::new();
    let mut executed: Vec<Value> = Vec::new();
    let mut input_errors: Vec<Value> = Vec::new();

    for (idx, raw_line) in text.lines().enumerate() {
        let line_number = idx + 1;
        if raw_line.trim().is_empty() {
            continue;
        }
        let row: Value = match serde_json::from_str(raw_line) {
            Ok(Value::Object(obj)) => Value::Object(obj),
            Ok(_) => {
                input_errors.push(json!({
                    "line": line_number,
                    "cause": "línea inválida: la línea no es un objeto JSON",
                }));
                continue;
            }
            Err(exc) => {
                input_errors.push(json!({
                    "line": line_number,
                    "cause": format!("línea inválida: {exc}"),
                }));
                continue;
            }
        };
        let Some(visual_id) = row
            .get("visual_id")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
        else {
            input_errors.push(json!({
                "line": line_number,
                "cause": "visual_id ausente o no str",
            }));
            continue;
        };
        let Some(measure) = row
            .get("measure")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
        else {
            input_errors.push(json!({
                "line": line_number,
                "cause": "measure ausente o no str",
            }));
            continue;
        };
        let status_val = row.get("status");
        let status = status_val.and_then(Value::as_str);
        let is_executed = match status {
            Some("executed") => true,
            Some("error" | "skipped") => false,
            _ => {
                let shown = match status_val {
                    Some(Value::String(s)) => py_str(s),
                    Some(other) => other.to_string(),
                    None => "None".to_owned(),
                };
                input_errors.push(json!({
                    "line": line_number,
                    "cause": format!("status desconocido: {shown}"),
                }));
                continue;
            }
        };
        if is_executed && !row.get("value").is_some_and(Value::is_number) {
            input_errors.push(json!({
                "line": line_number,
                "cause": "executed sin valor numérico válido",
            }));
            continue;
        }
        if let Some(previous) = rows_by_visual.get(&visual_id) {
            let prev_measure = previous
                .get("measure")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let reason = if prev_measure != measure {
                format!(
                    "{AMBIGUOUS_REASON} {}: {} vs {}",
                    py_str(&visual_id),
                    py_str(prev_measure),
                    py_str(&measure)
                )
            } else {
                format!(
                    "duplicate trace rows for visual/measure {}: {}",
                    py_str(&visual_id),
                    py_str(&measure)
                )
            };
            input_errors.push(json!({
                "line": line_number,
                "cause": &reason,
            }));
            ambiguous.insert(visual_id, reason);
            continue;
        }
        order.push(visual_id.clone());
        rows_by_visual.insert(visual_id, row.clone());
        if is_executed {
            executed.push(row);
        }
    }

    for visual_id in ambiguous.keys() {
        rows_by_visual.remove(visual_id);
    }
    order.retain(|vid| rows_by_visual.contains_key(vid));
    executed.retain(|row| {
        row.get("visual_id")
            .and_then(Value::as_str)
            .is_some_and(|vid| rows_by_visual.contains_key(vid))
    });

    Ok(ParsedNumericTrace {
        order,
        rows_by_visual,
        executed,
        input_errors,
        ambiguous,
    })
}

fn run_g0_numeric_flow(
    inventory_path: &Path,
    web_report_path: &Path,
    dax_report_path: &Path,
    streams: &mut Streams<'_>,
) -> Outcome {
    let raw_inventory = read_bounded_bytes(inventory_path, MAX_DAX_FILE_BYTES, "G0 inventory")?;
    let inv_sha = sha256_lower_hex(&raw_inventory);
    let inv_text = decode_utf8_strip_bom(&raw_inventory, "G0 inventory")?;
    let inventory: Value = serde_json::from_str(&inv_text).map_err(|error| {
        Failure::new(format!(
            "Invalid JSON in {}: {error}",
            inventory_path.display()
        ))
    })?;
    let root = std::env::current_dir().map_err(Failure::from)?;
    let case_paths = executable_demo_payloads(&inventory, &root);
    if case_paths.is_empty() {
        return Err(Failure::new(format!(
            "el inventario {} no lista demos ejecutables con payload",
            inventory_path.display()
        )));
    }
    let mut web_report = evaluate_web_numeric_corpus(&case_paths, &root)?;
    if let Some(obj) = web_report.as_object_mut() {
        obj.insert(
            "source_inventory".to_owned(),
            json!({
                "path": inventory_path.to_string_lossy(),
                "sha256": inv_sha,
                "package": inventory.get("package").cloned().unwrap_or(Value::Null),
                "denominator_totals": inventory
                    .get("denominator")
                    .and_then(|d| d.get("totals"))
                    .cloned()
                    .unwrap_or(Value::Null),
            }),
        );
        obj.insert(
            "dax_side".to_owned(),
            json!({
                "operator_status": dataviz_dax_pending_corpus::PENDING_OPERATOR_STATUS,
                "cause": dataviz_dax_pending_corpus::PENDING_OPERATOR_CAUSE,
                "detail": "la ejecución DAX corresponde al operador UI (Luna); ver reporte de consultas pendientes",
            }),
        );
    }
    let dax_report = build_pending_dax_report(&case_paths)?;
    write_text_file(web_report_path, &json_pretty(&web_report)?)?;
    write_text_file(dax_report_path, &json_pretty(&dax_report)?)?;
    writeln!(streams.out, "web oracle -> {}", web_report_path.display())?;
    writeln!(streams.out, "dax pending -> {}", dax_report_path.display())?;
    if let Some(totals) = web_report.get("totals") {
        writeln!(streams.out, "{}", json_pretty(totals)?)?;
    }
    Ok(0)
}

pub fn run_validate_numeric(args: &[String], streams: &mut Streams<'_>) -> Outcome {
    let parser = Parser::new(
        "dataviz-tools validate-dax-numeric",
        "Runner de validacion numerica DAX sobre un trace JSONL de ejecucion.",
        NUMERIC_ARGS,
    );
    let matches = parser.parse(args)?;

    if let Some(inv) = matches.get("--g0-inventory") {
        let web_out = Path::new(matches.or("--web-oracle-report", DEFAULT_WEB_ORACLE_REPORT));
        let dax_out = Path::new(matches.or("--dax-pending-report", DEFAULT_DAX_PENDING_REPORT));
        return run_g0_numeric_flow(Path::new(inv), web_out, dax_out, streams);
    }

    let (Some(trace_raw), Some(report_raw)) = (matches.get("--trace"), matches.get("--report"))
    else {
        return Err(parser.error("--g0-inventory o --trace/--report son obligatorios"));
    };
    let render_plan_opt = matches.get("--render-plan");
    let semantic_ir_opt = matches.get("--semantic-ir");
    if render_plan_opt.is_some() != semantic_ir_opt.is_some() {
        return Err(parser.error("--render-plan y --semantic-ir deben aparecer juntos"));
    }

    let parsed = parse_numeric_trace(Path::new(trace_raw))?;
    let mut oracle_dicts: Vec<Value> = Vec::new();
    let mut query_dicts: Vec<Value> = Vec::new();
    if let (Some(plan_raw), Some(ir_raw)) = (render_plan_opt, semantic_ir_opt) {
        let plan = read_json_file(Path::new(plan_raw), MAX_DAX_FILE_BYTES, "RenderPlan")?;
        let model = read_json_file(Path::new(ir_raw), MAX_DAX_FILE_BYTES, "SemanticModel")?;
        let oracles = extract_visual_oracles(&plan, &model)?;
        let queries = generate_dax_queries(&plan, &model, &HashMap::new())?;
        for oracle in oracles {
            oracle_dicts.push(json!({
                "visual_id": oracle.get("visual_id").cloned().unwrap_or(Value::Null),
                "measure": oracle.get("measure").cloned().unwrap_or(Value::Null),
                "expected_value": oracle.get("expected_value").cloned().unwrap_or(Value::Null),
                "tolerance": oracle.get("tolerance").cloned().unwrap_or_else(|| json!(0.001)),
            }));
        }
        if oracle_dicts.is_empty() && !parsed.order.is_empty() {
            for vid in &parsed.order {
                let row = &parsed.rows_by_visual[vid];
                oracle_dicts.push(json!({
                    "visual_id": vid,
                    "measure": row.get("measure").cloned().unwrap_or(Value::Null),
                    "expected_value": null,
                    "tolerance": 0.001,
                }));
            }
        }
        for query in queries {
            query_dicts.push(json!({
                "visual_id": query.get("visual_id").cloned().unwrap_or(Value::Null),
                "measure": query.get("measure").cloned().unwrap_or(Value::Null),
            }));
        }
    } else {
        for vid in &parsed.order {
            let row = &parsed.rows_by_visual[vid];
            oracle_dicts.push(json!({
                "visual_id": vid,
                "measure": row.get("measure").cloned().unwrap_or(Value::Null),
                "expected_value": null,
                "tolerance": 0.001,
            }));
        }
    }

    let oracle_visuals: HashSet<String> = oracle_dicts
        .iter()
        .filter_map(|item| {
            item.get("visual_id")
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
        .collect();
    for vid in &parsed.order {
        if !oracle_visuals.contains(vid) {
            let row = &parsed.rows_by_visual[vid];
            oracle_dicts.push(json!({
                "visual_id": vid,
                "measure": row.get("measure").cloned().unwrap_or(Value::Null),
                "expected_value": null,
                "tolerance": 0.001,
            }));
        }
    }

    let mut results = Map::new();
    for row in &parsed.executed {
        if let (Some(vid), Some(val)) = (
            row.get("visual_id").and_then(Value::as_str),
            row.get("value").and_then(Value::as_f64),
        ) {
            results.insert(vid.to_owned(), json!(val));
        }
    }
    let compared = compare_dax_corpus(&oracle_dicts, &query_dicts, &results)?;
    let mut comparisons_by_visual: HashMap<String, Value> = HashMap::new();
    for item in compared {
        if let Some(vid) = item.get("visual_id").and_then(Value::as_str) {
            comparisons_by_visual.insert(vid.to_owned(), item);
        }
    }

    let mut comparisons = Vec::with_capacity(oracle_dicts.len());
    let mut count_match = 0usize;
    let mut count_mismatch = 0usize;
    let mut count_not_evaluable = 0usize;

    for oracle in &oracle_dicts {
        let visual_id = oracle
            .get("visual_id")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let oracle_measure = oracle
            .get("measure")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let (status, detail, reason) = match parsed.rows_by_visual.get(visual_id) {
            None => (
                "not_evaluable".to_owned(),
                String::new(),
                parsed
                    .ambiguous
                    .get(visual_id)
                    .cloned()
                    .unwrap_or_else(|| MISSING_TRACE_ROW.to_owned()),
            ),
            Some(row) => {
                let row_measure = row
                    .get("measure")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                if row_measure != oracle_measure {
                    (
                        "not_evaluable".to_owned(),
                        "measure mismatch".to_owned(),
                        format!(
                            "trace measure {} no coincide con oráculo {}",
                            py_str(row_measure),
                            py_str(oracle_measure)
                        ),
                    )
                } else {
                    let result = comparisons_by_visual.get(visual_id);
                    let st = result
                        .and_then(|r| r.get("status"))
                        .and_then(Value::as_str)
                        .unwrap_or("not_evaluable")
                        .to_owned();
                    let dt = result
                        .and_then(|r| r.get("detail"))
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_owned();
                    let cause = row
                        .get("cause")
                        .and_then(Value::as_str)
                        .filter(|c| !c.is_empty());
                    let rsn = if st == "not_evaluable" {
                        cause.unwrap_or("sin oráculo derivable").to_owned()
                    } else {
                        String::new()
                    };
                    (st, dt, rsn)
                }
            }
        };
        match status.as_str() {
            "match" => count_match += 1,
            "mismatch" => count_mismatch += 1,
            _ => count_not_evaluable += 1,
        }
        comparisons.push(json!({
            "visual_id": visual_id,
            "measure": oracle_measure,
            "status": status,
            "detail": detail,
            "reason": reason,
        }));
    }

    let report = json!({
        "generated_at": Utc::now().to_rfc3339(),
        "counts": {
            "match": count_match,
            "mismatch": count_mismatch,
            "not_evaluable": count_not_evaluable,
            "input_errors": parsed.input_errors.len(),
        },
        "comparisons": comparisons,
        "input_errors": parsed.input_errors,
        "pending_execution": false,
    });
    let report_path = Path::new(report_raw);
    write_text_file(report_path, &json_pretty(&report)?)?;
    writeln!(streams.out, "report -> {}", report_path.display())?;
    Ok(0)
}

fn not_evaluable_table(
    visual_id: &str,
    measure: &str,
    cause: &str,
    actual_rows: u64,
    oracle_status: Option<&str>,
) -> Value {
    let mut obj = Map::new();
    obj.insert("visual_id".to_owned(), Value::String(visual_id.to_owned()));
    obj.insert("measure".to_owned(), Value::String(measure.to_owned()));
    obj.insert(
        "status".to_owned(),
        Value::String("not_evaluable".to_owned()),
    );
    obj.insert("cause".to_owned(), Value::String(cause.to_owned()));
    obj.insert("expected_rows".to_owned(), json!(0));
    obj.insert("actual_rows".to_owned(), json!(actual_rows));
    obj.insert("checked_values".to_owned(), json!(0));
    obj.insert("missing_groups".to_owned(), json!([]));
    obj.insert("extra_groups".to_owned(), json!([]));
    obj.insert("value_mismatches".to_owned(), json!([]));
    if let Some(status) = oracle_status {
        obj.insert("oracle_status".to_owned(), Value::String(status.to_owned()));
    }
    Value::Object(obj)
}

fn expression_is_blank_under_empty_sets(
    expression: Option<&Value>,
    empty_sets: &HashSet<String>,
) -> bool {
    let Some(map) = expression.and_then(Value::as_object) else {
        return false;
    };
    match map.get("kind").and_then(Value::as_str) {
        Some("literal") => map.get("value").is_none_or(Value::is_null),
        Some("set_membership") => map
            .get("name")
            .and_then(Value::as_str)
            .is_some_and(|name| empty_sets.contains(name)),
        Some("conditional") => {
            let Some(children) = map.get("children").and_then(Value::as_array) else {
                return false;
            };
            children.len() == 3
                && expression_is_blank_under_empty_sets(Some(&children[1]), empty_sets)
                && expression_is_blank_under_empty_sets(Some(&children[2]), empty_sets)
        }
        _ => false,
    }
}

fn empty_set_boolean_fields(semantic_model: Option<&Value>) -> Vec<String> {
    let Some(model) = semantic_model.and_then(Value::as_object) else {
        return Vec::new();
    };
    let mut empty_sets = HashSet::new();
    if let Some(parameters) = model.get("parameters").and_then(Value::as_array) {
        for param in parameters {
            let Some(obj) = param.as_object() else {
                continue;
            };
            let is_empty_list = obj
                .get("default_value")
                .and_then(Value::as_array)
                .is_some_and(Vec::is_empty);
            if is_empty_list
                && let Some(name) = obj.get("name").and_then(Value::as_str)
                && !name.is_empty()
            {
                empty_sets.insert(name.to_owned());
            }
        }
    }
    let mut fields = HashSet::new();
    if let Some(entities) = model.get("entities").and_then(Value::as_array) {
        for entity in entities {
            let Some(entity_fields) = entity.get("fields").and_then(Value::as_array) else {
                continue;
            };
            for field in entity_fields {
                let Some(obj) = field.as_object() else {
                    continue;
                };
                if obj.get("data_type").and_then(Value::as_str) == Some("boolean")
                    && let Some(name) = obj.get("name").and_then(Value::as_str)
                    && !name.is_empty()
                    && expression_is_blank_under_empty_sets(obj.get("expression"), &empty_sets)
                {
                    fields.insert(name.to_owned());
                }
            }
        }
    }
    let mut sorted: Vec<String> = fields.into_iter().collect();
    sorted.sort();
    sorted
}

fn expression_contains_empty_string(expression: Option<&Value>) -> bool {
    let Some(map) = expression.and_then(Value::as_object) else {
        return false;
    };
    if map.get("kind").and_then(Value::as_str) == Some("literal")
        && map.get("value").and_then(Value::as_str) == Some("")
    {
        return true;
    }
    map.get("children")
        .and_then(Value::as_array)
        .is_some_and(|children| {
            children
                .iter()
                .any(|child| expression_contains_empty_string(Some(child)))
        })
}

fn blank_empty_string_fields(semantic_model: Option<&Value>) -> Vec<String> {
    let Some(model) = semantic_model.and_then(Value::as_object) else {
        return Vec::new();
    };
    let mut fields = HashSet::new();
    if let Some(entities) = model.get("entities").and_then(Value::as_array) {
        for entity in entities {
            let Some(entity_fields) = entity.get("fields").and_then(Value::as_array) else {
                continue;
            };
            for field in entity_fields {
                let Some(obj) = field.as_object() else {
                    continue;
                };
                if obj.get("data_type").and_then(Value::as_str) == Some("string")
                    && let Some(name) = obj.get("name").and_then(Value::as_str)
                    && !name.is_empty()
                    && expression_contains_empty_string(obj.get("expression"))
                {
                    fields.insert(name.to_owned());
                }
            }
        }
    }
    let mut sorted: Vec<String> = fields.into_iter().collect();
    sorted.sort();
    sorted
}

fn visual_case_surrogates(
    visual: &Value,
    case_surrogates: &HashMap<(String, String), String>,
) -> Map<String, Value> {
    let mut resolved = Map::new();
    let Some(query) = visual.get("query").and_then(Value::as_object) else {
        return resolved;
    };
    let default_entity = query
        .get("from_datasource")
        .and_then(Value::as_str)
        .unwrap_or("");
    let Some(group_by) = query.get("group_by").and_then(Value::as_array) else {
        return resolved;
    };
    for expression in group_by {
        let Some(obj) = expression.as_object() else {
            continue;
        };
        if obj.get("kind").and_then(Value::as_str) != Some("field_ref") {
            continue;
        }
        let name = obj.get("name").and_then(Value::as_str).unwrap_or("");
        let entity = obj
            .get("entity")
            .and_then(Value::as_str)
            .filter(|e| !e.is_empty())
            .unwrap_or(default_entity);
        if !name.is_empty()
            && let Some(surrogate) = case_surrogates.get(&(entity.to_owned(), name.to_owned()))
        {
            resolved.insert(name.to_owned(), Value::String(surrogate.clone()));
        }
    }
    resolved
}

fn expected_measure(visual: &Value, result: &Map<String, Value>) -> Option<String> {
    if let Some(value_role) = visual
        .get("data_roles")
        .and_then(|roles| roles.get("value"))
        .and_then(Value::as_str)
        && let Some(name) = value_role.strip_prefix("measure:")
    {
        return Some(name.to_owned());
    }
    if let Some(selections) = visual
        .get("query")
        .and_then(|q| q.get("select"))
        .and_then(Value::as_array)
    {
        for selection in selections {
            if let Some(expr) = selection.get("expression").and_then(Value::as_object)
                && expr.get("kind").and_then(Value::as_str) == Some("measure_ref")
                && let Some(name) = expr.get("name").and_then(Value::as_str)
                && !name.is_empty()
            {
                return Some(name.to_owned());
            }
        }
    }
    let measures: Vec<String> = result
        .keys()
        .filter_map(|col| col.strip_prefix("measure:").map(str::to_owned))
        .collect();
    if measures.len() == 1 {
        measures.into_iter().next()
    } else {
        None
    }
}

fn load_oracle_visuals(path: &Path, case_id: &str) -> Outcome<HashMap<String, Value>> {
    let report = read_json_file(path, MAX_DAX_FILE_BYTES, "Web oracle report")?;
    let mut map = HashMap::new();
    let Some(cases) = report.get("cases").and_then(Value::as_array) else {
        return Ok(map);
    };
    let Some(case) = cases
        .iter()
        .find(|item| item.get("case_id").and_then(Value::as_str) == Some(case_id))
    else {
        return Ok(map);
    };
    if let Some(visuals) = case.get("visuals").and_then(Value::as_array) {
        for item in visuals {
            if let Some(vid) = item.get("visual_id").and_then(Value::as_str) {
                map.insert(vid.to_owned(), item.clone());
            }
        }
    }
    Ok(map)
}

enum TableWorkItem {
    Comparison(Value),
    Trace(Value),
}

pub fn run_validate_table(args: &[String], streams: &mut Streams<'_>) -> Outcome {
    let parser = Parser::new(
        "dataviz-tools validate-dax-table",
        "Valida trazas DAX tabulares contra resultados web con oraculo independiente.",
        TABLE_ARGS,
    );
    let matches = parser.parse(args)?;
    let case_id = matches.text("--case-id");
    let payload = read_json_file(
        Path::new(matches.text("--payload")),
        MAX_DAX_FILE_BYTES,
        "DAX table payload",
    )?;
    let trace_raw = read_bounded_bytes(
        Path::new(matches.text("--trace")),
        MAX_DAX_FILE_BYTES,
        "DAX table trace",
    )?;
    let trace_text = decode_utf8_strip_bom(&trace_raw, "DAX table trace")?;
    let mut trace_rows = Vec::new();
    for line in trace_text.lines() {
        if line.trim().is_empty() {
            continue;
        }
        let row: Value = serde_json::from_str(line)
            .map_err(|error| Failure::new(format!("Invalid JSONL in trace: {error}")))?;
        trace_rows.push(row);
    }
    let oracle_visuals = match matches.get("--web-oracle") {
        Some(path) => Some(load_oracle_visuals(Path::new(path), case_id)?),
        None => None,
    };
    let semantic_model = match matches.get("--query-context") {
        Some(path) => {
            let ctx = read_json_file(Path::new(path), MAX_DAX_FILE_BYTES, "query_context")?;
            ctx.get("semantic_model").cloned()
        }
        None => None,
    };
    let case_surrogates = match matches.get("--pbip-root") {
        Some(path) => discover_case_surrogates(Path::new(path))?,
        None => HashMap::new(),
    };

    let mut visuals_order = Vec::new();
    let mut visuals_map: HashMap<String, Value> = HashMap::new();
    if let Some(plan_visuals) = payload
        .get("plan")
        .and_then(|p| p.get("visuals"))
        .and_then(Value::as_array)
    {
        for visual in plan_visuals {
            if let Some(name) = visual.get("name").and_then(Value::as_str) {
                if !visuals_map.contains_key(name) {
                    visuals_order.push(name.to_owned());
                }
                visuals_map.insert(name.to_owned(), visual.clone());
            }
        }
    }
    let expected_map = payload
        .get("results")
        .and_then(|r| r.get("visuals"))
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();

    let blank_false = empty_set_boolean_fields(semantic_model.as_ref());
    let blank_empty = blank_empty_string_fields(semantic_model.as_ref());

    let mut traces_by_query: HashMap<(String, String), Vec<Value>> = HashMap::new();
    let mut trace_order: Vec<(String, String)> = Vec::new();
    for trace in trace_rows {
        let vid = trace
            .get("visual_id")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        let measure = trace
            .get("measure")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        let key = (vid, measure);
        if !traces_by_query.contains_key(&key) {
            trace_order.push(key.clone());
        }
        traces_by_query.entry(key).or_default().push(trace);
    }

    let mut ordered_visual_ids = visuals_order;
    for vid in expected_map.keys() {
        if !ordered_visual_ids.contains(vid) {
            ordered_visual_ids.push(vid.clone());
        }
    }
    if let Some(oracles) = &oracle_visuals {
        let mut extra: Vec<&String> = oracles
            .iter()
            .filter(|(vid, oracle)| {
                !ordered_visual_ids.contains(*vid)
                    && oracle.get("status").and_then(Value::as_str) == Some("match")
            })
            .map(|(vid, _)| vid)
            .collect();
        extra.sort();
        for vid in extra {
            ordered_visual_ids.push(vid.clone());
        }
    }

    let mut expected_queries: HashSet<(String, String)> = HashSet::new();
    let mut work_items: Vec<TableWorkItem> = Vec::new();

    for visual_id in &ordered_visual_ids {
        let visual = visuals_map.get(visual_id);
        let result = expected_map.get(visual_id).and_then(Value::as_object);
        let measure_columns: Vec<String> = result
            .map(|r| {
                r.keys()
                    .filter(|col| col.starts_with("measure:"))
                    .cloned()
                    .collect()
            })
            .unwrap_or_default();
        let oracle = oracle_visuals.as_ref().and_then(|map| map.get(visual_id));
        let oracle_status = oracle.and_then(|o| o.get("status").and_then(Value::as_str));

        if measure_columns.is_empty() {
            if oracle_status == Some("match") {
                work_items.push(TableWorkItem::Comparison(not_evaluable_table(
                    visual_id,
                    "",
                    "independent web oracle numeric visual missing expected payload result",
                    0,
                    Some("match"),
                )));
            }
            continue;
        }
        let (Some(visual), Some(result)) = (visual, result) else {
            work_items.push(TableWorkItem::Comparison(not_evaluable_table(
                visual_id,
                "",
                "expected numeric visual missing from payload plan",
                0,
                oracle_status,
            )));
            continue;
        };
        let mut measure = expected_measure(visual, result);
        if measure.is_none() {
            let trace_measures: HashSet<&str> = trace_order
                .iter()
                .filter(|(vid, _)| vid == visual_id)
                .map(|(_, m)| m.as_str())
                .collect();
            if trace_measures.len() == 1 {
                measure = trace_measures.into_iter().next().map(str::to_owned);
            }
        }
        let Some(measure) = measure else {
            let formatted: Vec<String> = measure_columns.iter().map(|c| py_str(c)).collect();
            work_items.push(TableWorkItem::Comparison(not_evaluable_table(
                visual_id,
                "",
                &format!(
                    "expected numeric visual has ambiguous measure contract: [{}]",
                    formatted.join(", ")
                ),
                0,
                oracle_status,
            )));
            continue;
        };
        let key = (visual_id.clone(), measure.clone());
        expected_queries.insert(key.clone());
        match traces_by_query.get(&key) {
            None => {
                let mut cause =
                    "expected DAX trace/query result missing for numeric visual".to_owned();
                if oracle_visuals.is_some() && oracle.is_none() {
                    cause.push_str("; independent web oracle result missing");
                }
                work_items.push(TableWorkItem::Comparison(not_evaluable_table(
                    visual_id,
                    &measure,
                    &cause,
                    0,
                    oracle_status,
                )));
            }
            Some(traces) if traces.len() > 1 => {
                let actual_rows: u64 = traces
                    .iter()
                    .map(|t| t.get("row_count").and_then(Value::as_u64).unwrap_or(0))
                    .sum();
                work_items.push(TableWorkItem::Comparison(not_evaluable_table(
                    visual_id,
                    &measure,
                    &format!("duplicate DAX trace/query results: {}", traces.len()),
                    actual_rows,
                    oracle_status,
                )));
            }
            Some(traces) => {
                work_items.push(TableWorkItem::Trace(traces[0].clone()));
            }
        }
    }

    for key in &trace_order {
        if expected_queries.contains(key) {
            continue;
        }
        let traces = &traces_by_query[key];
        if traces.len() == 1 {
            work_items.push(TableWorkItem::Trace(traces[0].clone()));
        } else {
            let actual_rows: u64 = traces
                .iter()
                .map(|t| t.get("row_count").and_then(Value::as_u64).unwrap_or(0))
                .sum();
            work_items.push(TableWorkItem::Comparison(not_evaluable_table(
                &key.0,
                &key.1,
                &format!("duplicate DAX trace/query results: {}", traces.len()),
                actual_rows,
                None,
            )));
        }
    }

    let mut comparisons = Vec::with_capacity(work_items.len());
    for item in work_items {
        let trace = match item {
            TableWorkItem::Comparison(comp) => {
                comparisons.push(comp);
                continue;
            }
            TableWorkItem::Trace(trace) => trace,
        };
        let visual_id = trace.get("visual_id").and_then(Value::as_str).unwrap_or("");
        let measure = trace.get("measure").and_then(Value::as_str).unwrap_or("");
        let row_count = trace.get("row_count").and_then(Value::as_u64).unwrap_or(0);
        if let Some(oracles) = &oracle_visuals {
            let Some(oracle) = oracles.get(visual_id) else {
                comparisons.push(not_evaluable_table(
                    visual_id,
                    measure,
                    "independent web oracle result missing",
                    row_count,
                    Some("missing"),
                ));
                continue;
            };
            let o_status = oracle
                .get("status")
                .and_then(Value::as_str)
                .unwrap_or("unknown");
            if o_status != "match" {
                let o_cause = oracle
                    .get("cause")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("unspecified");
                comparisons.push(not_evaluable_table(
                    visual_id,
                    measure,
                    &format!("independent web oracle {o_status}: {o_cause}"),
                    row_count,
                    Some(o_status),
                ));
                continue;
            }
        }
        if trace.get("status").and_then(Value::as_str) != Some("executed") {
            let cause = trace
                .get("cause")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .unwrap_or("DAX query not executed");
            comparisons.push(not_evaluable_table(visual_id, measure, cause, 0, None));
            continue;
        }
        let Some(rows) = trace.get("rows").and_then(Value::as_array) else {
            comparisons.push(not_evaluable_table(
                visual_id,
                measure,
                "executed DAX query result rows missing",
                row_count,
                None,
            ));
            continue;
        };
        let (Some(visual), Some(expected_res)) = (
            visuals_map.get(visual_id),
            expected_map.get(visual_id).filter(|v| v.is_object()),
        ) else {
            comparisons.push(not_evaluable_table(
                visual_id,
                measure,
                "visual or expected runtime result missing from payload",
                row_count,
                None,
            ));
            continue;
        };
        let response = call_engine(
            "DAX table comparator",
            json!({
                "protocol": dataviz_dax_table_result_comparator::PROTOCOL,
                "visual_id": visual_id,
                "measure": measure,
                "visual": visual,
                "expected_result": expected_res,
                "actual_rows": rows,
                "relative_tolerance": 1e-9_f64,
                "absolute_tolerance": 1e-8_f64,
                "blank_false_group_fields": blank_false,
                "blank_empty_string_group_fields": blank_empty,
                "case_surrogate_group_fields": Value::Object(visual_case_surrogates(visual, &case_surrogates)),
            }),
            dataviz_dax_table_result_comparator::run,
        )?;
        let result = response
            .get("result")
            .cloned()
            .ok_or_else(|| Failure::new("DAX table comparator response missing result."))?;
        comparisons.push(result);
    }

    let mut count_match = 0u64;
    let mut count_mismatch = 0u64;
    let mut count_not_evaluable = 0u64;
    let mut checked_values = 0u64;
    for item in &comparisons {
        match item.get("status").and_then(Value::as_str) {
            Some("match") => count_match += 1,
            Some("mismatch") => count_mismatch += 1,
            _ => count_not_evaluable += 1,
        }
        checked_values += item
            .get("checked_values")
            .and_then(Value::as_u64)
            .unwrap_or(0);
    }

    let sorted_surrogates: BTreeMap<String, String> = case_surrogates
        .into_iter()
        .map(|((table, field), surrogate)| (format!("{table}.{field}"), surrogate))
        .collect();

    let report = json!({
        "schema_version": "1.1.0",
        "case_id": case_id,
        "generated_at": Local::now().to_rfc3339(),
        "independent_oracle_enforced": oracle_visuals.is_some(),
        "case_surrogates": sorted_surrogates,
        "counts": {
            "match": count_match,
            "mismatch": count_mismatch,
            "not_evaluable": count_not_evaluable,
        },
        "checked_values": checked_values,
        "comparisons": comparisons,
    });
    let report_path = Path::new(matches.text("--report"));
    write_text_file(report_path, &json_pretty(&report)?)?;
    let summary_line = serde_json::to_string(&json!({
        "case_id": case_id,
        "match": count_match,
        "mismatch": count_mismatch,
        "not_evaluable": count_not_evaluable,
        "checked_values": checked_values,
    }))
    .map_err(|error| Failure::new(format!("Failed to serialize summary: {error}")))?;
    writeln!(streams.out, "{summary_line}")?;
    Ok(
        if count_match > 0 && count_mismatch == 0 && count_not_evaluable == 0 {
            0
        } else {
            1
        },
    )
}
