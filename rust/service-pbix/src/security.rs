use std::collections::HashSet;

use dataviz_credential_safety::{
    MAX_BYTES, MAX_DEPTH, MAX_NODES, MAX_TEXT_BYTES, PROTOCOL as CS_PROTOCOL, REDACTED,
    execute_bytes, sanitize_text as cs_sanitize_text,
};
use serde_json::{Map, Value, json};

use crate::error::{PbixModelError, PbixResult};
use crate::types::{CredentialFinding, CredentialScanReport};

fn report_from_cs(report: dataviz_credential_safety::Report) -> CredentialScanReport {
    CredentialScanReport {
        findings: report
            .findings
            .into_iter()
            .map(|f| CredentialFinding {
                kind: f.kind.to_owned(),
                severity: f.severity.to_owned(),
                source: f.source,
                line: f.line,
                message: f.message,
            })
            .collect(),
        scanned_files: report.scanned_files,
        redactions: report.redactions,
        skipped_files: report.skipped_files,
    }
}

fn parse_report_value(value: &Value) -> PbixResult<CredentialScanReport> {
    let obj = value
        .as_object()
        .ok_or_else(|| PbixModelError::invalid("invalid_scan_report"))?;
    let findings_arr = obj
        .get("findings")
        .and_then(Value::as_array)
        .ok_or_else(|| PbixModelError::invalid("invalid_scan_report"))?;
    let mut findings = Vec::with_capacity(findings_arr.len());
    for entry in findings_arr {
        let fm = entry
            .as_object()
            .ok_or_else(|| PbixModelError::invalid("invalid_scan_report"))?;
        let kind = fm
            .get("kind")
            .and_then(Value::as_str)
            .ok_or_else(|| PbixModelError::invalid("invalid_scan_report"))?;
        let severity = fm
            .get("severity")
            .and_then(Value::as_str)
            .ok_or_else(|| PbixModelError::invalid("invalid_scan_report"))?;
        let source = fm
            .get("source")
            .and_then(Value::as_str)
            .ok_or_else(|| PbixModelError::invalid("invalid_scan_report"))?;
        let line = match fm.get("line") {
            Some(Value::Null) | None => None,
            Some(v) => Some(
                usize::try_from(
                    v.as_u64()
                        .ok_or_else(|| PbixModelError::invalid("invalid_scan_report"))?,
                )
                .map_err(|_| PbixModelError::invalid("invalid_scan_report"))?,
            ),
        };
        let message = fm
            .get("message")
            .and_then(Value::as_str)
            .ok_or_else(|| PbixModelError::invalid("invalid_scan_report"))?;
        findings.push(CredentialFinding {
            kind: kind.to_owned(),
            severity: severity.to_owned(),
            source: source.to_owned(),
            line,
            message: message.to_owned(),
        });
    }
    let scanned_files = usize::try_from(
        obj.get("scanned_files")
            .and_then(Value::as_u64)
            .unwrap_or(0),
    )
    .map_err(|_| PbixModelError::invalid("invalid_scan_report"))?;
    let redactions = usize::try_from(obj.get("redactions").and_then(Value::as_u64).unwrap_or(0))
        .map_err(|_| PbixModelError::invalid("invalid_scan_report"))?;
    let skipped_files = usize::try_from(
        obj.get("skipped_files")
            .and_then(Value::as_u64)
            .unwrap_or(0),
    )
    .map_err(|_| PbixModelError::invalid("invalid_scan_report"))?;
    Ok(CredentialScanReport {
        findings,
        scanned_files,
        redactions,
        skipped_files,
    })
}

pub fn sanitize_text(text: &str, source: &str) -> (String, CredentialScanReport) {
    let (safe, report) = cs_sanitize_text(text, source);
    (safe, report_from_cs(report))
}

fn is_blank_value(value: &Value) -> bool {
    match value {
        Value::Null => true,
        Value::Bool(false) => true,
        Value::String(s) => s.is_empty(),
        _ => false,
    }
}

fn encode_json_nodes(
    value: &Value,
    depth: usize,
    text_bytes: &mut usize,
    nodes: &mut Vec<Value>,
) -> PbixResult<()> {
    if depth > MAX_DEPTH {
        return Err(PbixModelError::budget("output_limit"));
    }
    if nodes.len() >= MAX_NODES {
        return Err(PbixModelError::budget("output_limit"));
    }
    match value {
        Value::String(text) => {
            *text_bytes = text_bytes
                .checked_add(text.len())
                .filter(|&n| n <= MAX_TEXT_BYTES)
                .ok_or_else(|| PbixModelError::budget("output_limit"))?;
            nodes.push(json!(["s", text]));
        }
        Value::Array(items) => {
            nodes.push(json!(["l", items.len()]));
            for item in items {
                encode_json_nodes(item, depth + 1, text_bytes, nodes)?;
            }
        }
        Value::Object(map) => {
            let mut keys = Vec::with_capacity(map.len());
            let mut blanks = Vec::with_capacity(map.len());
            for (k, v) in map {
                *text_bytes = text_bytes
                    .checked_add(k.len())
                    .filter(|&n| n <= MAX_TEXT_BYTES)
                    .ok_or_else(|| PbixModelError::budget("output_limit"))?;
                keys.push(Value::String(k.clone()));
                blanks.push(Value::Bool(is_blank_value(v)));
            }
            nodes.push(json!(["d", keys, blanks]));
            for v in map.values() {
                encode_json_nodes(v, depth + 1, text_bytes, nodes)?;
            }
        }
        _ => {
            nodes.push(json!(["o"]));
        }
    }
    Ok(())
}

fn decode_json_node(original: &Value, nodes: &[Value], cursor: &mut usize) -> PbixResult<Value> {
    let entry = nodes
        .get(*cursor)
        .and_then(Value::as_array)
        .ok_or_else(|| PbixModelError::invalid("invalid_scan_report"))?;
    *cursor += 1;
    let tag = entry.first().and_then(Value::as_str).unwrap_or_default();
    match (tag, entry.len()) {
        ("s", 2) => {
            let text = entry[1]
                .as_str()
                .ok_or_else(|| PbixModelError::invalid("invalid_scan_report"))?;
            Ok(Value::String(text.to_owned()))
        }
        ("o", 1) => Ok(original.clone()),
        ("l", 2) => {
            let items = original
                .as_array()
                .ok_or_else(|| PbixModelError::invalid("invalid_scan_report"))?;
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                out.push(decode_json_node(item, nodes, cursor)?);
            }
            Ok(Value::Array(out))
        }
        ("d", 2) => {
            let map = original
                .as_object()
                .ok_or_else(|| PbixModelError::invalid("invalid_scan_report"))?;
            let mut out = Map::with_capacity(map.len());
            for (k, v) in map {
                let replacement = nodes
                    .get(*cursor)
                    .and_then(Value::as_array)
                    .ok_or_else(|| PbixModelError::invalid("invalid_scan_report"))?;
                if replacement.len() == 2
                    && replacement[0].as_str() == Some("s")
                    && replacement[1].as_str() == Some(REDACTED)
                    && !matches!(v, Value::String(_))
                {
                    *cursor += 1;
                    out.insert(k.clone(), Value::String(REDACTED.to_owned()));
                } else {
                    out.insert(k.clone(), decode_json_node(v, nodes, cursor)?);
                }
            }
            Ok(Value::Object(out))
        }
        _ => Err(PbixModelError::invalid("invalid_scan_report")),
    }
}

pub fn sanitize_json_value(
    value: &Value,
    source: &str,
) -> PbixResult<(Value, CredentialScanReport)> {
    let mut nodes = Vec::new();
    let mut text_bytes = 0usize;
    encode_json_nodes(value, 0, &mut text_bytes, &mut nodes)?;
    let request = json!({
        "protocol": CS_PROTOCOL,
        "op": "sanitize_json_value",
        "source": source,
        "nodes": nodes,
    });
    let payload =
        serde_json::to_vec(&request).map_err(|_| PbixModelError::invalid("invalid_scan_report"))?;
    if payload.len() > MAX_BYTES {
        return Err(PbixModelError::budget("output_limit"));
    }
    let raw_response = execute_bytes(&payload);
    let response: Value = serde_json::from_slice(&raw_response)
        .map_err(|_| PbixModelError::invalid("invalid_scan_report"))?;
    if response.get("status").and_then(Value::as_str) != Some("ok") {
        let code = response
            .get("code")
            .and_then(Value::as_str)
            .unwrap_or("invalid_input");
        return if code == "budget" {
            Err(PbixModelError::budget("output_limit"))
        } else {
            Err(PbixModelError::invalid("invalid_scan_report"))
        };
    }
    let result = response
        .get("result")
        .and_then(Value::as_object)
        .ok_or_else(|| PbixModelError::invalid("invalid_scan_report"))?;
    let out_nodes = result
        .get("nodes")
        .and_then(Value::as_array)
        .ok_or_else(|| PbixModelError::invalid("invalid_scan_report"))?;
    let report = result
        .get("report")
        .ok_or_else(|| PbixModelError::invalid("invalid_scan_report"))
        .and_then(parse_report_value)?;
    let mut cursor = 0usize;
    let safe = decode_json_node(value, out_nodes, &mut cursor)?;
    if cursor != out_nodes.len() {
        return Err(PbixModelError::invalid("invalid_scan_report"));
    }
    Ok((safe, report))
}

pub fn merge_reports(
    reports: impl IntoIterator<Item = CredentialScanReport>,
    scanned_files: usize,
    skipped_files: usize,
) -> CredentialScanReport {
    let mut seen: HashSet<(String, String, Option<usize>, String)> = HashSet::new();
    let mut findings = Vec::new();
    let mut redactions = 0usize;
    let mut total_skipped = skipped_files;
    for report in reports {
        redactions = redactions.saturating_add(report.redactions);
        total_skipped = total_skipped.saturating_add(report.skipped_files);
        for finding in report.findings {
            let key = (
                finding.kind.clone(),
                finding.source.clone(),
                finding.line,
                finding.message.clone(),
            );
            if seen.insert(key) {
                findings.push(finding);
            }
        }
    }
    CredentialScanReport {
        findings,
        scanned_files,
        redactions,
        skipped_files: total_skipped,
    }
}

pub fn sanitize_model(model: &Value) -> PbixResult<(Value, CredentialScanReport)> {
    let (mut safe, scan) = sanitize_json_value(model, "DataModel")?;
    let mut scans = vec![scan];
    if let Some(expressions) = safe.get_mut("expressions").and_then(Value::as_array_mut) {
        for expr in expressions {
            let (Some(name_raw), Some(expr_raw)) = (
                expr.get("name").and_then(Value::as_str).map(str::to_owned),
                expr.get("expression")
                    .and_then(Value::as_str)
                    .map(str::to_owned),
            ) else {
                continue;
            };
            let compact: String = name_raw
                .chars()
                .filter(|c| !dataviz_pycompat::is_space(*c))
                .collect();
            let mut probe = Map::new();
            probe.insert(compact.clone(), Value::String(expr_raw.clone()));
            let (parameter, report) = sanitize_json_value(&Value::Object(probe), "Expression")?;
            if parameter.get(&compact).and_then(Value::as_str) == Some(REDACTED)
                && expr_raw != REDACTED
            {
                scans.push(report);
                if let Some(obj) = expr.as_object_mut() {
                    obj.insert("expression".to_owned(), Value::String(REDACTED.to_owned()));
                }
            }
        }
    }
    Ok((safe, merge_reports(scans, 1, 0)))
}

pub fn verify_model_scan(
    model: &Value,
    previous: &CredentialScanReport,
) -> PbixResult<(Value, CredentialScanReport)> {
    let (safe, scan) = sanitize_json_value(model, "DataModel")?;
    let changed = safe != *model;
    let mut merged = merge_reports(
        [previous.clone(), scan],
        previous.scanned_files,
        previous.skipped_files,
    );
    if !changed {
        merged.redactions = previous.redactions;
    }
    Ok((safe, merged))
}
