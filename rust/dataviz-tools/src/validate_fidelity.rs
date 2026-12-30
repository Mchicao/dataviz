use std::collections::BTreeMap;
use std::path::Path;

use dataviz_pycompat::is_printable;
use serde_json::{Map, Value, json};

use crate::cli::{Arg, Failure, Outcome, Parser, Streams};
use crate::fs_util::{decode_utf8_strip_bom, json_pretty, read_bounded_bytes, write_text_file};

const USAGE_LINE: &str = "usage: dataviz-tools validate-fidelity [-h] {assess,verify}";
const HELP_TEXT: &str = "\
usage: dataviz-tools validate-fidelity [-h] {assess,verify}

Fidelity oracle: assess a migration or verify a report.

commands:
  assess   Run the oracle and write a report.
  verify   Re-validate an existing report JSON.

options:
  -h, --help  show this help message and exit
";

const ASSESS_ARGS: &[Arg] = &[
    Arg::value(&["--model"], "SemanticModel JSON path.").required(),
    Arg::value(&["--project"], "Serialized PBIPProject JSON path.").required(),
    Arg::value(&["--presentation"], "Optional PresentationIR JSON path."),
    Arg::value(&["--interaction"], "Optional InteractionIR JSON path."),
    Arg::value(&["--values"], "Optional JSON list of value checks."),
    Arg::value(
        &["--forecasts"],
        "Optional JSON list of forecast contract assessments.",
    ),
    Arg::value(&["--origin"], "OriginKind value of the source."),
    Arg::value(
        &["--out"],
        "Output report path (default: fidelity_report.json).",
    ),
    Arg::flag(&["--accept"], "Mark the report accepted."),
    Arg::flag(
        &["--strict"],
        "Exit non-zero when the report is not accepted.",
    ),
];

const VERIFY_ARGS: &[Arg] = &[
    Arg::value(&["--report"], "FidelityReport JSON path.").required(),
    Arg::value(
        &["--gate-manifest"],
        "Optional evidence/liveness/comparison manifest.",
    ),
    Arg::flag(
        &["--require-accepted"],
        "Exit non-zero when the report is not accepted.",
    ),
];

const DEFAULT_MAX_EVIDENCE_AGE_MICROS: i64 = 86_400 * 1_000_000;

fn load_json(path: &Path, max_bytes: usize) -> Outcome<Value> {
    let raw = read_bounded_bytes(path, max_bytes, "Fidelity input")?;
    let text = decode_utf8_strip_bom(&raw, "Fidelity input")?;
    serde_json::from_str(&text)
        .map_err(|error| Failure::new(format!("invalid JSON in {}: {error}", path.display())))
}

fn str_field<'a>(value: &'a Value, key: &str) -> &'a str {
    value.get(key).and_then(Value::as_str).unwrap_or("")
}

fn num_or(value: &Value, key: &str, default: f64) -> f64 {
    value.get(key).and_then(Value::as_f64).unwrap_or(default)
}

fn checked_number(value: &Value, index: usize, key: &str) -> Outcome<f64> {
    value
        .get(key)
        .and_then(Value::as_f64)
        .filter(|number| number.is_finite())
        .ok_or_else(|| {
            Failure::new(format!(
                "--values item {index} requires a finite JSON number in '{key}'"
            ))
        })
}

fn escape_non_printable(ch: char) -> String {
    let code = ch as u32;
    if ch == '\n' {
        "\\n".to_owned()
    } else if ch == '\r' {
        "\\r".to_owned()
    } else if ch == '\t' {
        "\\t".to_owned()
    } else if code <= 0xff {
        format!("\\x{code:02x}")
    } else if code <= 0xffff {
        format!("\\u{code:04x}")
    } else {
        format!("\\U{code:08x}")
    }
}

fn collect_escapes(value: &Value, is_tmdl_content: bool, out: &mut BTreeMap<String, String>) {
    match value {
        Value::String(text) if !is_tmdl_content => {
            for ch in text.chars() {
                if !is_printable(ch) {
                    let key = ch.to_string();
                    out.entry(key).or_insert_with(|| escape_non_printable(ch));
                }
            }
        }
        Value::Object(map) => {
            let tmdl_file =
                is_tmdl_content || map.get("kind").and_then(Value::as_str) == Some("tmdl");
            for (key, item) in map {
                for ch in key.chars() {
                    if !is_printable(ch) {
                        let k = ch.to_string();
                        out.entry(k).or_insert_with(|| escape_non_printable(ch));
                    }
                }
                collect_escapes(item, tmdl_file && key == "content", out);
            }
        }
        Value::Array(items) => {
            for item in items {
                collect_escapes(item, is_tmdl_content, out);
            }
        }
        _ => {}
    }
}

fn normalize_model(raw: &Value) -> Outcome<Value> {
    let obj = raw
        .as_object()
        .ok_or_else(|| Failure::new("--model must point to a JSON object"))?;
    let entities = obj
        .get("entities")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .map(|entity| {
                    let fields = entity
                        .get("fields")
                        .and_then(Value::as_array)
                        .map(|list| {
                            list.iter()
                                .map(|field| json!({"name": str_field(field, "name")}))
                                .collect::<Vec<_>>()
                        })
                        .unwrap_or_default();
                    json!({
                        "name": str_field(entity, "name"),
                        "fields": fields,
                    })
                })
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let metrics = obj
        .get("metrics")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .map(|item| json!({"name": str_field(item, "name"), "entity": str_field(item, "entity")}))
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let relationships = obj
        .get("relationships")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .map(|item| {
                    json!({
                        "name": str_field(item, "name"),
                        "from_entity": str_field(item, "from_entity"),
                        "to_entity": str_field(item, "to_entity"),
                    })
                })
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let parameters = obj
        .get("parameters")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .map(|item| json!({"name": str_field(item, "name")}))
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let filters = obj
        .get("filters")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .map(|item| {
                    json!({
                        "name": str_field(item, "name"),
                        "operator": str_field(item, "operator"),
                    })
                })
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    Ok(json!({
        "name": str_field(raw, "name"),
        "entities": entities,
        "metrics": metrics,
        "relationships": relationships,
        "parameters": parameters,
        "filters": filters,
    }))
}

fn normalize_project(raw: &Value) -> Outcome<Value> {
    let files = raw
        .get("files")
        .and_then(Value::as_array)
        .ok_or_else(|| Failure::new("--project must contain a files list"))?;
    if files.len() > dataviz_fidelity_oracle::MAX_FILES {
        return Err(Failure::new("Fidelity oracle project file count exceeded."));
    }
    let normalized: Vec<Value> = files
        .iter()
        .map(|file| {
            json!({
                "relative_path": str_field(file, "relative_path"),
                "kind": str_field(file, "kind"),
                "content": str_field(file, "content"),
            })
        })
        .collect();
    Ok(json!({"files": normalized}))
}

fn normalize_presentation(raw: &Value) -> Outcome<Value> {
    let pages = raw
        .get("pages")
        .and_then(Value::as_array)
        .ok_or_else(|| Failure::new("--presentation must contain a pages list"))?;
    let normalized_pages: Vec<Value> = pages
        .iter()
        .map(|page| {
            let visuals = page
                .get("visuals")
                .and_then(Value::as_array)
                .map(|list| {
                    list.iter()
                        .map(|visual| {
                            let geom = visual.get("geometry").unwrap_or(&Value::Null);
                            let bindings = visual
                                .get("bindings")
                                .and_then(Value::as_array)
                                .map(|bs| {
                                    bs.iter()
                                        .map(|b| {
                                            let entity =
                                                ["entity", "entity_name", "table", "table_name"]
                                                    .iter()
                                                    .map(|key| str_field(b, key))
                                                    .find(|name| !name.is_empty())
                                                    .unwrap_or_default();
                                            json!({
                                                "field_name": str_field(b, "field_name"),
                                                "role": str_field(b, "role"),
                                                "entity": entity,
                                            })
                                        })
                                        .collect::<Vec<_>>()
                                })
                                .unwrap_or_default();
                            json!({
                                "visual_id": str_field(visual, "visual_id"),
                                "intent": str_field(visual, "intent"),
                                "title": str_field(visual, "title"),
                                "geometry": {
                                    "x": num_or(geom, "x", 0.0),
                                    "y": num_or(geom, "y", 0.0),
                                    "width": num_or(geom, "width", 0.0),
                                    "height": num_or(geom, "height", 0.0),
                                },
                                "bindings": bindings,
                            })
                        })
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            json!({
                "page_id": str_field(page, "page_id"),
                "name": str_field(page, "name"),
                "display_name": str_field(page, "display_name"),
                "width": num_or(page, "width", 0.0),
                "height": num_or(page, "height", 0.0),
                "visuals": visuals,
            })
        })
        .collect();
    Ok(json!({"pages": normalized_pages}))
}

fn normalize_interaction(raw: &Value) -> Outcome<Value> {
    let global_filters = raw
        .get("global_filters")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .map(|f| {
                    json!({
                        "name": str_field(f, "name"),
                        "operator": str_field(f, "operator"),
                    })
                })
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let pages = raw
        .get("pages")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .map(|page| {
                    let filters = page
                        .get("filters")
                        .and_then(Value::as_array)
                        .map(|list| {
                            list.iter()
                                .map(|f| {
                                    json!({
                                        "name": str_field(f, "name"),
                                        "operator": str_field(f, "operator"),
                                    })
                                })
                                .collect::<Vec<_>>()
                        })
                        .unwrap_or_default();
                    let cross_filters = page
                        .get("cross_filters")
                        .and_then(Value::as_array)
                        .map(|list| {
                            list.iter()
                                .map(|cf| {
                                    let targets = cf
                                        .get("target_visual_ids")
                                        .and_then(Value::as_array)
                                        .map(|ts| {
                                            ts.iter()
                                                .filter_map(Value::as_str)
                                                .map(str::to_owned)
                                                .collect::<Vec<_>>()
                                        })
                                        .unwrap_or_default();
                                    json!({
                                        "rule_id": str_field(cf, "rule_id"),
                                        "source_visual_id": str_field(cf, "source_visual_id"),
                                        "target_visual_ids": targets,
                                        "behavior": str_field(cf, "behavior"),
                                        "bidirectional": cf.get("bidirectional").and_then(Value::as_bool).unwrap_or(false),
                                    })
                                })
                                .collect::<Vec<_>>()
                        })
                        .unwrap_or_default();
                    json!({
                        "page_id": str_field(page, "page_id"),
                        "filters": filters,
                        "cross_filters": cross_filters,
                    })
                })
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    Ok(json!({
        "global_filters": global_filters,
        "pages": pages,
    }))
}

fn normalize_value_checks(raw: &Value) -> Outcome<Vec<Value>> {
    let items = raw
        .as_array()
        .ok_or_else(|| Failure::new("--values must point to a JSON list of value checks"))?;
    let mut out = Vec::with_capacity(items.len());
    for (index, item) in items.iter().enumerate() {
        let obj = item
            .as_object()
            .ok_or_else(|| Failure::new(format!("--values item {index} must be a JSON object")))?;
        let expected = checked_number(item, index, "expected")?;
        let actual = checked_number(item, index, "actual")?;
        let name = str_field(item, "name");
        let source_id = obj
            .get("source_id")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| format!("value:{name}"));
        let element_kind = obj
            .get("element_kind")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .unwrap_or("calculation");
        out.push(json!({
            "name": name,
            "expected": expected,
            "actual": actual,
            "source_id": source_id,
            "element_kind": element_kind,
        }));
    }
    Ok(out)
}

fn normalize_forecasts(raw: &Value) -> Outcome<Vec<Value>> {
    let items = raw.as_array().ok_or_else(|| {
        Failure::new("--forecasts must point to a JSON list of forecast assessments")
    })?;
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let Some(obj) = item.as_object() else {
            continue;
        };
        let name = str_field(item, "name");
        let spec = obj
            .get("spec")
            .and_then(Value::as_object)
            .ok_or_else(|| Failure::new("ForecastAssessment.spec must be a mapping"))?;
        for required in ["time_field", "value_field", "period", "horizon"] {
            if !spec.contains_key(required) {
                return Err(Failure::new(format!(
                    "ForecastAssessment.spec is missing forecast-contract key: {required}"
                )));
            }
        }
        let metadata = obj
            .get("metadata")
            .and_then(Value::as_object)
            .ok_or_else(|| Failure::new("ForecastAssessment.metadata must be a mapping"))?;
        let fidelity = metadata
            .get("fidelity")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        if fidelity != "approximate" {
            return Err(Failure::new(
                "ForecastAssessment.metadata['fidelity'] must be 'approximate'",
            ));
        }
        let source_id = obj
            .get("source_id")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| format!("forecast:{name}"));
        let algorithm = metadata
            .get("algorithm")
            .and_then(Value::as_str)
            .unwrap_or("unknown");
        let limitations = metadata
            .get("limitations")
            .and_then(Value::as_array)
            .map(|list| {
                list.iter()
                    .filter_map(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        out.push(json!({
            "name": name,
            "source_id": source_id,
            "trace_path": str_field(item, "trace_path"),
            "algorithm": algorithm,
            "limitations": limitations,
        }));
    }
    Ok(out)
}

fn print_summary(report: &Value, streams: &mut Streams<'_>) -> Outcome<()> {
    let profile = report.get("profile").unwrap_or(&Value::Null);
    let summary = report.get("summary").unwrap_or(&Value::Null);
    let total = summary.get("total").and_then(Value::as_u64).unwrap_or(0);
    let native = summary.get("native").and_then(Value::as_u64).unwrap_or(0);
    let extended = summary.get("extended").and_then(Value::as_u64).unwrap_or(0);
    let approximate = summary
        .get("approximate")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let unsupported = summary
        .get("unsupported")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let manual_review = summary
        .get("manual_review")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let mean_conf = summary
        .get("mean_confidence")
        .and_then(Value::as_f64)
        .unwrap_or(0.0);
    let accepted = report
        .get("accepted")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let py_accepted = if accepted { "True" } else { "False" };

    writeln!(
        streams.out,
        "destination : {}",
        str_field(profile, "destination")
    )?;
    writeln!(
        streams.out,
        "origin      : {}",
        str_field(profile, "origin")
    )?;
    writeln!(streams.out, "total       : {total}")?;
    writeln!(
        streams.out,
        "levels      : native={native} extended={extended} approximate={approximate} unsupported={unsupported}"
    )?;
    writeln!(streams.out, "manual_review: {manual_review}")?;
    writeln!(streams.out, "mean_conf   : {mean_conf:.3}")?;
    writeln!(streams.out, "accepted    : {py_accepted}")?;
    if let Some(counts) = summary.get("reason_code_counts").and_then(Value::as_object)
        && !counts.is_empty()
    {
        let mut sorted = BTreeMap::new();
        for (k, v) in counts {
            sorted.insert(k.as_str(), v.as_u64().unwrap_or(0));
        }
        let details: Vec<String> = sorted
            .into_iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect();
        writeln!(streams.out, "reasons     : {}", details.join(", "))?;
    }
    Ok(())
}

fn cmd_assess(args: &[String], streams: &mut Streams<'_>) -> Outcome {
    let parser = Parser::new(
        "dataviz-tools validate-fidelity assess",
        "Run the oracle and write a report.",
        ASSESS_ARGS,
    );
    let matches = parser.parse(args)?;
    let model = normalize_model(&load_json(
        Path::new(matches.text("--model")),
        dataviz_fidelity_oracle::MAX_BYTES,
    )?)?;
    let project = normalize_project(&load_json(
        Path::new(matches.text("--project")),
        dataviz_fidelity_oracle::MAX_BYTES,
    )?)?;
    let presentation = match matches.get("--presentation") {
        Some(path) => normalize_presentation(&load_json(
            Path::new(path),
            dataviz_fidelity_oracle::MAX_BYTES,
        )?)?,
        None => Value::Null,
    };
    let interaction = match matches.get("--interaction") {
        Some(path) => normalize_interaction(&load_json(
            Path::new(path),
            dataviz_fidelity_oracle::MAX_BYTES,
        )?)?,
        None => Value::Null,
    };
    let value_checks = match matches.get("--values") {
        Some(path) => Value::Array(normalize_value_checks(&load_json(
            Path::new(path),
            dataviz_fidelity_oracle::MAX_BYTES,
        )?)?),
        None => Value::Array(Vec::new()),
    };
    let forecasts = match matches.get("--forecasts") {
        Some(path) => Value::Array(normalize_forecasts(&load_json(
            Path::new(path),
            dataviz_fidelity_oracle::MAX_BYTES,
        )?)?),
        None => Value::Array(Vec::new()),
    };
    let origin = matches.or("--origin", "unknown");
    let accepted = matches.flag("--accept");
    let mut request = json!({
        "protocol": dataviz_fidelity_oracle::PROTOCOL,
        "destination": "power_bi_pbip",
        "origin": origin,
        "tolerances": {
            "value_abs": 1e-9,
            "value_rel": 1e-6,
            "geometry_abs": 1.0,
            "confidence_native": 0.99,
            "confidence_extended": 0.85,
            "confidence_approximate": 0.6,
        },
        "model": model,
        "project": project,
        "presentation": presentation,
        "interaction": interaction,
        "value_checks": value_checks,
        "forecasts": forecasts,
        "accepted": accepted,
        "evidence": [],
        "reviewed_by": "",
        "notes": "",
    });
    let mut escapes = BTreeMap::new();
    collect_escapes(&request, false, &mut escapes);
    if let Some(obj) = request.as_object_mut() {
        let mut escape_map = Map::new();
        for (k, v) in escapes {
            escape_map.insert(k, Value::String(v));
        }
        obj.insert("repr_escapes".to_owned(), Value::Object(escape_map));
    }
    let payload = serde_json::to_vec(&request)
        .map_err(|error| Failure::new(format!("Fidelity oracle encoding failed: {error}")))?;
    if payload.len() > dataviz_fidelity_oracle::MAX_BYTES {
        return Err(Failure::new(
            "Fidelity oracle serialized input budget exceeded.",
        ));
    }
    let response: Value = serde_json::from_slice(&dataviz_fidelity_oracle::execute_bytes(&payload))
        .map_err(|error| Failure::new(format!("Fidelity oracle invalid response: {error}")))?;
    if response.get("status").and_then(Value::as_str) != Some("ok") {
        let message = response
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("fidelity oracle failed");
        return Err(Failure::new(message));
    }
    let report = response
        .get("report")
        .ok_or_else(|| Failure::new("Fidelity oracle response missing report."))?;
    print_summary(report, streams)?;
    let out_path = matches.or("--out", "fidelity_report.json");
    let rendered = json_pretty(report)?;
    write_text_file(Path::new(out_path), &format!("{rendered}\n"))?;
    writeln!(streams.out, "report written: {out_path}")?;
    let report_accepted = report
        .get("accepted")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    Ok(if !matches.flag("--strict") || report_accepted {
        0
    } else {
        1
    })
}

fn lowercase_hash_map(raw: &Value) -> Map<String, Value> {
    let mut out = Map::new();
    if let Some(map) = raw.as_object() {
        for (k, v) in map {
            let val = v.as_str().unwrap_or("").to_ascii_lowercase();
            out.insert(k.clone(), Value::String(val));
        }
    }
    out
}

fn cmd_verify(args: &[String], streams: &mut Streams<'_>) -> Outcome {
    let parser = Parser::new(
        "dataviz-tools validate-fidelity verify",
        "Re-validate an existing report JSON.",
        VERIFY_ARGS,
    );
    let matches = parser.parse(args)?;
    let report = load_json(
        Path::new(matches.text("--report")),
        dataviz_fidelity_oracle::MAX_BYTES,
    )?;
    if report.get("schema_version").and_then(Value::as_str) != Some("1.0.0") {
        return Err(Failure::new(
            "FidelityReport schema_version incompatible (expected '1.0.0').",
        ));
    }
    print_summary(&report, streams)?;
    let mut accepted = report
        .get("accepted")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    if let Some(manifest_path) = matches.get("--gate-manifest") {
        let manifest = load_json(Path::new(manifest_path), dataviz_fidelity_gate::MAX_BYTES)?;
        if !manifest.is_object() {
            return Err(Failure::new("--gate-manifest must point to a JSON object"));
        }
        let summary = report.get("summary").unwrap_or(&Value::Null);
        let evidence = match manifest.get("evidence").filter(|v| v.is_object()) {
            Some(ev) => json!({
                "hashes": lowercase_hash_map(ev.get("hashes").unwrap_or(&Value::Null)),
                "expected_hashes": lowercase_hash_map(manifest.get("expected_hashes").unwrap_or(&Value::Null)),
                "captured_at": str_field(ev, "captured_at"),
            }),
            None => Value::Null,
        };
        let liveness: Vec<Value> = manifest
            .get("liveness")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter(|item| item.is_object())
                    .map(|item| {
                        json!({
                            "visual_id": str_field(item, "visual_id"),
                            "policy": item.get("policy").and_then(Value::as_str).unwrap_or("requires_marks"),
                            "row_count": item.get("row_count").and_then(Value::as_u64).unwrap_or(0),
                            "mark_count": item.get("mark_count").and_then(Value::as_u64).unwrap_or(0),
                            "error": str_field(item, "error"),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        let degradations: Vec<Value> = manifest
            .get("degradations")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter(|item| item.is_object())
                    .map(|item| {
                        json!({
                            "category": str_field(item, "category"),
                            "element_id": str_field(item, "element_id"),
                            "reason": str_field(item, "reason"),
                            "source_ref": str_field(item, "source_ref"),
                            "severity": item.get("severity").and_then(Value::as_str).unwrap_or("warning"),
                            "waiver_id": str_field(item, "waiver_id"),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        let comparisons: Vec<Value> = manifest
            .get("comparisons")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter(|item| item.is_object())
                    .map(|item| {
                        json!({
                            "page_id": str_field(item, "page_id"),
                            "status": str_field(item, "status"),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        let expected_visual_ids: Vec<String> = manifest
            .get("expected_visual_ids")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default();
        let expected_page_ids: Vec<String> = manifest
            .get("expected_page_ids")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default();
        let request = serde_json::to_vec(&json!({
            "protocol": dataviz_fidelity_gate::PROTOCOL,
            "report": {
                "total": summary.get("total").and_then(Value::as_u64).unwrap_or(0),
                "unsupported": summary.get("unsupported").and_then(Value::as_u64).unwrap_or(0),
                "manual_review": summary.get("manual_review").and_then(Value::as_u64).unwrap_or(0),
                "accepted": accepted,
            },
            "evidence": evidence,
            "liveness": liveness,
            "degradations": degradations,
            "comparisons": comparisons,
            "now": Value::Null,
            "max_evidence_age_micros": DEFAULT_MAX_EVIDENCE_AGE_MICROS,
            "expected_visual_ids": expected_visual_ids,
            "expected_page_ids": expected_page_ids,
        }))
        .map_err(|error| Failure::new(format!("Fidelity gate encoding failed: {error}")))?;
        let response: Value = serde_json::from_slice(&dataviz_fidelity_gate::execute_bytes(
            &request,
        ))
        .map_err(|error| Failure::new(format!("Fidelity gate invalid response: {error}")))?;
        if response.get("status").and_then(Value::as_str) != Some("ok") {
            let message = response
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("fidelity gate rejected the request");
            return Err(Failure::new(message));
        }
        let decision = response
            .get("decision")
            .ok_or_else(|| Failure::new("Fidelity gate response missing decision."))?;
        accepted = decision
            .get("accepted")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        writeln!(
            streams.out,
            "gate_status : {}",
            str_field(decision, "status")
        )?;
        if let Some(blockers) = decision.get("blockers").and_then(Value::as_array) {
            for blocker in blockers {
                writeln!(
                    streams.out,
                    "blocker     : {}",
                    blocker.as_str().unwrap_or_default()
                )?;
            }
        }
        if let Some(pending) = decision.get("pending").and_then(Value::as_array) {
            for item in pending {
                writeln!(
                    streams.out,
                    "pending     : {}",
                    item.as_str().unwrap_or_default()
                )?;
            }
        }
    }
    if matches.flag("--require-accepted") && !accepted {
        writeln!(
            streams.out,
            "FAIL: report is not accepted (golden rule: acceptance is explicit)."
        )?;
        return Ok(1);
    }
    writeln!(
        streams.out,
        "OK: report re-validated; acceptance read verbatim (not inferred from JSON)."
    )?;
    Ok(0)
}

pub fn run(args: &[String], streams: &mut Streams<'_>) -> Outcome {
    let Some(subcommand) = args.first() else {
        return Err(Failure::Usage(format!(
            "{USAGE_LINE}\ndataviz-tools validate-fidelity: error: the following arguments are required: command"
        )));
    };
    let rest = &args[1..];
    match subcommand.as_str() {
        "-h" | "--help" => Err(Failure::Help(HELP_TEXT.to_owned())),
        "assess" => cmd_assess(rest, streams),
        "verify" => cmd_verify(rest, streams),
        other => Err(Failure::Usage(format!(
            "{USAGE_LINE}\ndataviz-tools validate-fidelity: error: argument command: invalid choice: '{other}' (choose from assess, verify)"
        ))),
    }
}

#[test]
fn fidelity_inputs_preserve_binding_identity() {
    let presentation = normalize_presentation(&json!({"pages":[{"visuals":[{"bindings":[
        {"field_name":"Id", "role":"x_axis", "table":"Orders", "display_name":"Caption"}
    ]}]}]}))
    .unwrap();
    assert_eq!(
        presentation["pages"][0]["visuals"][0]["bindings"][0],
        json!({"field_name":"Id", "role":"x_axis", "entity":"Orders"})
    );
    let model = normalize_model(&json!({"metrics":[{"name":"Total", "entity":"Sales"}]})).unwrap();
    assert_eq!(model["metrics"][0]["entity"], "Sales");
}
