use std::collections::BTreeMap;
use std::fs;
use std::io::Read;
use std::path::{Component, Path, PathBuf};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use chrono::{Local, Utc};
use serde_json::{Map, Value, json};
use zip::ZipArchive;

use crate::cli::{Arg, Failure, Outcome, Parser, Streams};
use crate::dax_common::read_json_file;
use crate::engine::{call_engine, run_engine};
use crate::fs_util::{
    decode_utf8_strip_bom, is_symlink_or_junction, json_pretty, read_bounded_bytes,
    sha256_lower_hex, write_text_file,
};

const MAX_SOURCE_BYTES: usize = 128 * 1024 * 1024;
const MAX_PAIRINGS_BYTES: usize = 16 * 1024 * 1024;

const RESCORE_ARGS: &[Arg] = &[
    Arg::value(
        &["--pairings"],
        "JSON file with explicit source/payload pairings.",
    )
    .required(),
    Arg::value(
        &["--oracle-dir"],
        "Directory where extracted reference payloads are written.",
    )
    .required(),
    Arg::value(&["--output"], "Output rescore matrix JSON path.").required(),
    Arg::value(
        &["--root"],
        "Optional workspace root for resolving relative pairing paths (default: cwd).",
    ),
];

const COMPARE_VISUAL_ARGS: &[Arg] = &[
    Arg::value(
        &["--request"],
        "JSON file with a dataviz.visual_similarity.v1 request.",
    ),
    Arg::value(&["--reference"], "Raw RGB/RGBA reference buffer path."),
    Arg::value(&["--actual"], "Raw RGB/RGBA actual buffer path."),
    Arg::value(&["--width"], "Image width in pixels."),
    Arg::value(&["--height"], "Image height in pixels."),
    Arg::value(&["--channels"], "Channels per pixel (3 or 4, default: 3)."),
    Arg::value(
        &["--changed-channel-delta"],
        "Per-channel threshold for changed pixel detection (default: 12).",
    ),
    Arg::value(
        &["--background-floor"],
        "Background luminance floor (default: 245).",
    ),
    Arg::value(&["--page-id"], "Optional page identifier."),
    Arg::value(&["--regions"], "JSON file with visual regions array."),
    Arg::value(&["--out"], "Optional output JSON report path."),
];

const FIDELITY_CORPUS_ARGS: &[Arg] = &[
    Arg::value(&["--manifest"], "Fidelity corpus manifest JSON path.").required(),
    Arg::value(
        &["--root"],
        "Optional corpus root directory for resolving evidence files.",
    ),
    Arg::value(&["--report"], "Optional output JSON report path."),
    Arg::flag(
        &["--require-accepted"],
        "Exit non-zero when the corpus report is not accepted.",
    ),
];

fn to_posix_relative(path: &Path, root: &Path) -> String {
    match path.strip_prefix(root) {
        Ok(rel) => rel.to_string_lossy().replace('\\', "/"),
        Err(_) => path.to_string_lossy().into_owned(),
    }
}

fn load_tableau_xml_and_member(source: &Path) -> Outcome<(String, String, String)> {
    if is_symlink_or_junction(source) {
        return Err(Failure::new(
            "Tableau source must not be a symlink or junction.",
        ));
    }
    let resolved = fs::canonicalize(source).map_err(|error| Failure::io(source, &error))?;
    let raw = read_bounded_bytes(&resolved, MAX_SOURCE_BYTES, "Visual origin oracle source")?;
    let source_sha = sha256_lower_hex(&raw);
    let ext = resolved
        .extension()
        .and_then(|value| value.to_str())
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();
    if ext == "twbx" {
        let cursor = std::io::Cursor::new(&raw);
        let mut archive = ZipArchive::new(cursor)
            .map_err(|error| Failure::new(format!("Invalid TWBX archive: {error}")))?;
        let mut twb_members: Vec<(usize, String, String, usize)> = Vec::new();
        for idx in 0..archive.len() {
            let entry = archive
                .by_index_raw(idx)
                .map_err(|error| Failure::new(format!("Invalid TWBX entry: {error}")))?;
            let name = entry
                .name()
                .map_err(|error| Failure::new(format!("Invalid TWBX member name: {error}")))?
                .into_owned();
            if name.to_ascii_lowercase().ends_with(".twb") {
                let parts = Path::new(&name).components().count();
                twb_members.push((parts, name.to_ascii_lowercase(), name, idx));
            }
        }
        twb_members.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
        let Some((_, _, member, twb_idx)) = twb_members.into_iter().next() else {
            return Err(Failure::new(format!(
                "TWBX sin workbook TWB: {}",
                resolved.display()
            )));
        };
        let twb_entry = archive
            .by_index(twb_idx)
            .map_err(|error| Failure::new(format!("Failed to open TWB entry: {error}")))?;
        if twb_entry.size() > dataviz_visual_origin_oracle::MAX_XML_BYTES as u64 {
            return Err(Failure::new(
                "Visual origin oracle XML exceeds its byte budget.",
            ));
        }
        let mut xml_bytes = Vec::new();
        twb_entry
            .take((dataviz_visual_origin_oracle::MAX_XML_BYTES as u64).saturating_add(1))
            .read_to_end(&mut xml_bytes)
            .map_err(|error| Failure::new(format!("Failed to read TWB entry: {error}")))?;
        if xml_bytes.len() > dataviz_visual_origin_oracle::MAX_XML_BYTES {
            return Err(Failure::new(
                "Visual origin oracle XML exceeds its byte budget.",
            ));
        }
        let xml = decode_utf8_strip_bom(&xml_bytes, "Visual origin oracle XML")?;
        return Ok((xml, member, source_sha));
    }
    if raw.len() > dataviz_visual_origin_oracle::MAX_XML_BYTES {
        return Err(Failure::new(
            "Visual origin oracle XML exceeds its byte budget.",
        ));
    }
    let member = resolved
        .file_name()
        .and_then(|value| value.to_str())
        .unwrap_or_default()
        .to_owned();
    let xml = decode_utf8_strip_bom(&raw, "Visual origin oracle XML")?;
    Ok((xml, member, source_sha))
}

fn extract_origin_oracle(source: &Path, case_id: &str, workspace_root: &Path) -> Outcome<Value> {
    let (xml, member, source_sha256) = load_tableau_xml_and_member(source)?;
    let resolved = fs::canonicalize(source).map_err(|error| Failure::io(source, &error))?;
    let response = call_engine(
        "Visual origin oracle",
        json!({
            "protocol": dataviz_visual_origin_oracle::PROTOCOL,
            "op": "extract_origin_plan",
            "xml": xml,
            "workbook_member": member,
        }),
        dataviz_visual_origin_oracle::run,
    )?;
    let plan = response
        .get("plan")
        .cloned()
        .ok_or_else(|| Failure::new("Visual origin oracle response missing plan."))?;
    let resolved_root =
        fs::canonicalize(workspace_root).unwrap_or_else(|_| workspace_root.to_path_buf());
    Ok(json!({
        "case_id": case_id,
        "source_artifact": to_posix_relative(&resolved, &resolved_root),
        "source_sha256": source_sha256,
        "generated_at": Utc::now().to_rfc3339(),
        "origin": "tableau",
        "plan": plan,
        "results": {
            "visuals": {},
        },
    }))
}

fn evaluate_visual_rubric(case_id: &str, payload: &Value, reference: &Value) -> Outcome<Value> {
    let response = call_engine(
        "Visual rubric",
        json!({
            "protocol": dataviz_visual_rubric::PROTOCOL,
            "op": "evaluate_case",
            "case_id": case_id,
            "payload": payload,
            "reference_payload": reference,
        }),
        dataviz_visual_rubric::run,
    )?;
    response
        .get("result")
        .cloned()
        .ok_or_else(|| Failure::new("Visual rubric response missing result."))
}

fn resolve_under(root: &Path, raw: &str) -> PathBuf {
    let candidate = Path::new(raw);
    if candidate.is_absolute() {
        candidate.to_path_buf()
    } else {
        root.join(candidate)
    }
}

pub fn run_rescore(args: &[String], streams: &mut Streams<'_>) -> Outcome {
    let parser = Parser::new(
        "dataviz-tools rescore-visual",
        "Re-score visual fidelity from explicit source/payload pairings.",
        RESCORE_ARGS,
    );
    let matches = parser.parse(args)?;
    let root = match matches.get("--root") {
        Some(raw) => {
            fs::canonicalize(Path::new(raw)).map_err(|error| Failure::io(Path::new(raw), &error))?
        }
        None => std::env::current_dir().map_err(Failure::from)?,
    };
    let pairings_raw = read_json_file(
        Path::new(matches.text("--pairings")),
        MAX_PAIRINGS_BYTES,
        "Visual pairings",
    )?;
    let pairings = match &pairings_raw {
        Value::Array(items) => items.as_slice(),
        Value::Object(map) => map
            .get("matrix")
            .or_else(|| map.get("pairings"))
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .ok_or_else(|| {
                Failure::new("pairings must be a list or a JSON object containing matrix/pairings")
            })?,
        _ => {
            return Err(Failure::new(
                "pairings must be a list or a JSON object containing matrix/pairings",
            ));
        }
    };
    let oracle_dir = Path::new(matches.text("--oracle-dir"));
    fs::create_dir_all(oracle_dir).map_err(|error| Failure::io(oracle_dir, &error))?;

    let mut matrix = Vec::with_capacity(pairings.len());
    let mut counts: BTreeMap<String, u64> = BTreeMap::new();

    for pairing in pairings {
        let obj = pairing
            .as_object()
            .ok_or_else(|| Failure::new("Each visual pairing must be a JSON object."))?;
        let case_id = obj
            .get("case_id")
            .and_then(Value::as_str)
            .ok_or_else(|| Failure::new("Visual pairing missing case_id."))?;
        let source_raw = obj
            .get("source_artifact")
            .and_then(Value::as_str)
            .ok_or_else(|| {
                Failure::new(format!("Visual pairing {case_id} missing source_artifact."))
            })?;
        let payload_raw = obj
            .get("actual_payload_path")
            .and_then(Value::as_str)
            .ok_or_else(|| {
                Failure::new(format!(
                    "Visual pairing {case_id} missing actual_payload_path."
                ))
            })?;
        let source = resolve_under(&root, source_raw);
        let payload_path = resolve_under(&root, payload_raw);
        if is_symlink_or_junction(&source) {
            return Err(Failure::new(
                "Tableau source must not be a symlink or junction.",
            ));
        }
        if !source.is_file() || !payload_path.is_file() {
            return Err(Failure::raised(
                "FileNotFoundError",
                format!("missing visual pairing input for {case_id}"),
            ));
        }
        let source_bytes = read_bounded_bytes(&source, MAX_SOURCE_BYTES, "Visual source")?;
        let payload_bytes = read_bounded_bytes(
            &payload_path,
            dataviz_visual_rubric::MAX_INPUT_BYTES,
            "Visual payload",
        )?;
        let source_sha = sha256_lower_hex(&source_bytes);
        let payload_sha = sha256_lower_hex(&payload_bytes);
        if let Some(declared) = obj
            .get("source_artifact_sha256")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            && declared != source_sha
        {
            return Err(Failure::raised(
                "ValueError",
                format!("source hash mismatch for {case_id}"),
            ));
        }
        if let Some(declared) = obj
            .get("sha256_actual_payload_file")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            && declared != payload_sha
        {
            return Err(Failure::raised(
                "ValueError",
                format!("payload hash mismatch for {case_id}"),
            ));
        }
        let reference = extract_origin_oracle(&source, case_id, &root)?;
        let reference_path = oracle_dir.join(case_id).join("reference_payload.json");
        let reference_text = json_pretty(&reference)?;
        write_text_file(&reference_path, &reference_text)?;
        let reference_sha = sha256_lower_hex(reference_text.as_bytes());
        let payload_text = decode_utf8_strip_bom(&payload_bytes, "Visual payload")?;
        let payload: Value = serde_json::from_str(&payload_text).map_err(|error| {
            Failure::new(format!(
                "Invalid JSON in {}: {error}",
                payload_path.display()
            ))
        })?;
        let rubric_result = evaluate_visual_rubric(case_id, &payload, &reference)?;
        let verdict = rubric_result
            .get("verdict")
            .and_then(Value::as_str)
            .unwrap_or("unknown")
            .to_owned();
        *counts.entry(verdict).or_insert(0) += 1;

        let mut row = Map::new();
        row.insert("case_id".to_owned(), Value::String(case_id.to_owned()));
        row.insert(
            "source_artifact".to_owned(),
            Value::String(to_posix_relative(&source, &root)),
        );
        row.insert(
            "source_artifact_sha256".to_owned(),
            Value::String(source_sha),
        );
        row.insert(
            "actual_payload_path".to_owned(),
            Value::String(to_posix_relative(&payload_path, &root)),
        );
        row.insert(
            "sha256_actual_payload_file".to_owned(),
            Value::String(payload_sha),
        );
        row.insert(
            "reference_payload_path".to_owned(),
            Value::String(to_posix_relative(&reference_path, &root)),
        );
        row.insert(
            "reference_payload_sha256".to_owned(),
            Value::String(reference_sha),
        );
        if let Some(rubric_map) = rubric_result.as_object() {
            for (k, v) in rubric_map {
                row.insert(k.clone(), v.clone());
            }
        }
        matrix.push(Value::Object(row));
    }

    let summary = json!({
        "cases": matrix.len(),
        "counts_by_verdict": counts,
    });
    let report = json!({
        "schema_version": "1.0.0",
        "generated_at": Local::now().to_rfc3339(),
        "oracle": "raw-tableau-xml-independent",
        "summary": summary,
        "matrix": matrix,
    });
    let out_path = Path::new(matches.text("--output"));
    write_text_file(out_path, &json_pretty(&report)?)?;
    let summary_line = serde_json::to_string(&report["summary"])
        .map_err(|error| Failure::new(format!("Failed to serialize summary: {error}")))?;
    writeln!(streams.out, "{summary_line}")?;
    Ok(0)
}

pub fn run_compare_visual(args: &[String], streams: &mut Streams<'_>) -> Outcome {
    let parser = Parser::new(
        "dataviz-tools compare-visual",
        "Compare two raw RGB/RGBA image buffers across visual regions.",
        COMPARE_VISUAL_ARGS,
    );
    let matches = parser.parse(args)?;
    let request_bytes = if let Some(req_path) = matches.get("--request") {
        read_bounded_bytes(
            Path::new(req_path),
            dataviz_visual_similarity::MAX_INPUT_BYTES,
            "Visual similarity request",
        )?
    } else {
        let Some(ref_path) = matches.get("--reference") else {
            return Err(parser
                .error("provide --request or --reference/--actual/--width/--height/--regions"));
        };
        let Some(act_path) = matches.get("--actual") else {
            return Err(parser.error("--actual is required when --request is omitted"));
        };
        let Some(regions_path) = matches.get("--regions") else {
            return Err(parser.error("--regions is required when --request is omitted"));
        };
        let width: usize = parser
            .number(&matches, "--width", "int")?
            .ok_or_else(|| parser.error("--width is required when --request is omitted"))?;
        let height: usize = parser
            .number(&matches, "--height", "int")?
            .ok_or_else(|| parser.error("--height is required when --request is omitted"))?;
        let channels: usize = parser.number(&matches, "--channels", "int")?.unwrap_or(3);
        let delta: u8 = parser
            .number(&matches, "--changed-channel-delta", "int")?
            .unwrap_or(12);
        let floor: u8 = parser
            .number(&matches, "--background-floor", "int")?
            .unwrap_or(245);
        let page_id = matches.or("--page-id", "");
        let ref_bytes = read_bounded_bytes(
            Path::new(ref_path),
            dataviz_visual_similarity::MAX_BUFFER_BYTES,
            "Reference buffer",
        )?;
        let act_bytes = read_bounded_bytes(
            Path::new(act_path),
            dataviz_visual_similarity::MAX_BUFFER_BYTES,
            "Actual buffer",
        )?;
        let regions = read_json_file(
            Path::new(regions_path),
            dataviz_visual_similarity::MAX_INPUT_BYTES,
            "Visual regions",
        )?;
        serde_json::to_vec(&json!({
            "protocol": dataviz_visual_similarity::PROTOCOL,
            "page_id": page_id,
            "width": width,
            "height": height,
            "channels": channels,
            "changed_channel_delta": delta,
            "background_floor": floor,
            "reference": STANDARD.encode(&ref_bytes),
            "actual": STANDARD.encode(&act_bytes),
            "regions": regions,
        }))
        .map_err(|error| Failure::new(format!("Visual similarity encoding failed: {error}")))?
    };

    let response = run_engine(
        "Visual similarity",
        &request_bytes,
        dataviz_visual_similarity::run,
    )?;
    let result = response
        .get("result")
        .ok_or_else(|| Failure::new("Visual similarity response missing result."))?;
    let rendered = json_pretty(result)?;
    if let Some(out_path) = matches.get("--out") {
        write_text_file(Path::new(out_path), &format!("{rendered}\n"))?;
    }
    writeln!(streams.out, "{rendered}")?;
    let failed = result.get("status").and_then(Value::as_str) == Some("failed");
    Ok(if failed { 1 } else { 0 })
}

fn collect_manifest_candidate_paths(manifest: &Value) -> Vec<String> {
    let mut paths = Vec::new();
    let Some(demos) = manifest.get("demos").and_then(Value::as_array) else {
        return paths;
    };
    for demo in demos {
        if let Some(src) = demo
            .get("source")
            .and_then(|s| s.get("path"))
            .and_then(Value::as_str)
        {
            paths.push(src.to_owned());
        }
        let Some(visuals) = demo.get("visuals").and_then(Value::as_array) else {
            continue;
        };
        for visual in visuals {
            let Some(checks) = visual.get("checks").and_then(Value::as_object) else {
                continue;
            };
            for check in checks.values() {
                if let Some(ev_path) = check
                    .get("evidence")
                    .and_then(|ev| ev.get("path"))
                    .and_then(Value::as_str)
                {
                    paths.push(ev_path.to_owned());
                }
            }
        }
    }
    paths
}

fn collect_corpus_files(manifest: &Value, root: &Path) -> Outcome<Map<String, Value>> {
    let resolved_root = fs::canonicalize(root).map_err(|error| Failure::io(root, &error))?;
    let mut files = Map::new();
    let mut total_bytes = 0usize;

    for raw_path in collect_manifest_candidate_paths(manifest) {
        if raw_path.trim().is_empty()
            || raw_path.contains('\0')
            || raw_path.starts_with('/')
            || raw_path.starts_with('\\')
        {
            continue;
        }
        let rel = Path::new(&raw_path);
        if rel.is_absolute()
            || rel.components().any(|component| {
                matches!(
                    component,
                    Component::ParentDir | Component::RootDir | Component::Prefix(_)
                )
            })
        {
            continue;
        }
        let mut parts: Vec<&str> = Vec::new();
        for segment in raw_path.split(['/', '\\']) {
            if segment.is_empty() || segment == "." {
                continue;
            }
            parts.push(segment);
        }
        let rel_key = if parts.is_empty() {
            ".".to_owned()
        } else {
            parts.join("/")
        };
        if files.contains_key(&rel_key) {
            continue;
        }
        if files.len() >= dataviz_fidelity_corpus::MAX_FILES {
            return Err(Failure::new("Fidelity corpus file count budget exceeded."));
        }
        let mut cur = root.to_path_buf();
        let mut missing = false;
        for part in &parts {
            cur.push(part);
            if is_symlink_or_junction(&cur) {
                return Err(Failure::new(
                    "Fidelity corpus artifact must not traverse symlinks.",
                ));
            }
            if fs::symlink_metadata(&cur).is_err() {
                missing = true;
                break;
            }
        }
        if missing {
            files.insert(rel_key, json!({"is_file": false, "raw_b64": null}));
            continue;
        }
        let Ok(meta) = fs::symlink_metadata(&cur) else {
            files.insert(rel_key, json!({"is_file": false, "raw_b64": null}));
            continue;
        };
        if is_symlink_or_junction(&cur) {
            return Err(Failure::new(
                "Fidelity corpus artifact must not be a symlink.",
            ));
        }
        if !meta.is_file() {
            files.insert(rel_key, json!({"is_file": false, "raw_b64": null}));
            continue;
        }
        let Ok(resolved_file) = fs::canonicalize(&cur) else {
            files.insert(rel_key, json!({"is_file": false, "raw_b64": null}));
            continue;
        };
        if !resolved_file.starts_with(&resolved_root) {
            return Err(Failure::new(
                "Fidelity corpus artifact escapes corpus root.",
            ));
        }
        let raw_bytes = read_bounded_bytes(
            &resolved_file,
            dataviz_fidelity_corpus::MAX_FILE_BYTES,
            "Fidelity corpus artifact",
        )?;
        total_bytes = total_bytes.saturating_add(raw_bytes.len());
        if total_bytes > dataviz_fidelity_corpus::MAX_BYTES {
            return Err(Failure::new(
                "Fidelity corpus total artifact budget exceeded.",
            ));
        }
        files.insert(
            rel_key,
            json!({
                "is_file": true,
                "raw_b64": STANDARD.encode(&raw_bytes),
            }),
        );
    }
    Ok(files)
}

pub fn run_validate_fidelity_corpus(args: &[String], streams: &mut Streams<'_>) -> Outcome {
    let parser = Parser::new(
        "dataviz-tools validate-fidelity-corpus",
        "Validate a v2.0.0 fidelity corpus manifest against rooted evidence files.",
        FIDELITY_CORPUS_ARGS,
    );
    let matches = parser.parse(args)?;
    let manifest = read_json_file(
        Path::new(matches.text("--manifest")),
        dataviz_fidelity_corpus::MAX_BYTES,
        "Fidelity corpus manifest",
    )?;
    let (has_root, files) = match matches.get("--root") {
        Some(raw) => (true, collect_corpus_files(&manifest, Path::new(raw))?),
        None => (false, Map::new()),
    };
    let request = serde_json::to_vec(&json!({
        "protocol": dataviz_fidelity_corpus::PROTOCOL,
        "manifest": manifest,
        "has_root": has_root,
        "files": files,
    }))
    .map_err(|error| Failure::new(format!("Fidelity corpus encoding failed: {error}")))?;
    let response: Value = serde_json::from_slice(&dataviz_fidelity_corpus::execute_bytes(&request))
        .map_err(|error| Failure::new(format!("Fidelity corpus invalid response: {error}")))?;
    if response.get("status").and_then(Value::as_str) != Some("ok") {
        let message = response
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("fidelity corpus validation failed");
        let code = response.get("code").and_then(Value::as_str);
        return match code {
            Some("invalid_input") => Err(Failure::raised("ValueError", message)),
            _ => Err(Failure::new(message)),
        };
    }
    let report = response
        .get("report")
        .ok_or_else(|| Failure::new("Fidelity corpus response missing report."))?;
    let rendered = json_pretty(report)?;
    if let Some(report_path) = matches.get("--report") {
        write_text_file(Path::new(report_path), &format!("{rendered}\n"))?;
    }
    writeln!(streams.out, "{rendered}")?;
    let accepted = report
        .get("accepted")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    Ok(if !matches.flag("--require-accepted") || accepted {
        0
    } else {
        1
    })
}
