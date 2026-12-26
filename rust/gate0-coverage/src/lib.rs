mod coverage;

use std::collections::BTreeMap;

use coverage::{
    AnalyzeCaseInput, FilterOccurrenceInput, ManifestInput, PageInput, RenderCaseInput,
    RenderOmissionInput, ReportCandidateInput, SourceInventoryInput, TextFileInput,
    analyze_gate0_case, render_gate0_markdown,
};
use serde_json::{Map, Value, json};

pub const PROTOCOL: &str = "dataviz.gate0_coverage.v1";
pub const MAX_INPUT_BYTES: usize = 24 * 1024 * 1024;
pub const MAX_OUTPUT_BYTES: usize = 16 * 1024 * 1024;
pub const MAX_JSON_DEPTH: usize = 64;
pub const MAX_JSON_NODES: usize = 1_500_000;
pub const MAX_ITEMS: usize = 65_536;
pub const MAX_STRING: usize = MAX_INPUT_BYTES;

fn envelope(status: &str, extra: Value) -> Value {
    let mut base = json!({"protocol": PROTOCOL, "status": status});
    if let (Some(target), Value::Object(fields)) = (base.as_object_mut(), extra) {
        target.extend(fields);
    }
    base
}

fn require_keys(obj: &Map<String, Value>, allowed: &[&str]) -> Result<(), &'static str> {
    if obj.len() != allowed.len() || !allowed.iter().all(|k| obj.contains_key(*k)) {
        return Err("bad_request_keys");
    }
    Ok(())
}

fn req_str<'a>(
    obj: &'a Map<String, Value>,
    key: &str,
    max_len: usize,
) -> Result<&'a str, &'static str> {
    let Some(val) = obj.get(key).and_then(Value::as_str) else {
        return Err("bad_string_field");
    };
    if val.len() > max_len {
        return Err("string_budget");
    }
    Ok(val)
}

fn req_bool(obj: &Map<String, Value>, key: &str) -> Result<bool, &'static str> {
    obj.get(key)
        .and_then(Value::as_bool)
        .ok_or("bad_bool_field")
}

fn req_usize(obj: &Map<String, Value>, key: &str) -> Result<usize, &'static str> {
    let Some(val) = obj.get(key) else {
        return Err("bad_int_field");
    };
    let Some(u) = val.as_u64() else {
        return Err("bad_int_field");
    };
    usize::try_from(u).map_err(|_| "int_range")
}

fn req_array<'a>(obj: &'a Map<String, Value>, key: &str) -> Result<&'a Vec<Value>, &'static str> {
    let Some(items) = obj.get(key).and_then(Value::as_array) else {
        return Err("bad_array_field");
    };
    if items.len() > MAX_ITEMS {
        return Err("item_budget");
    }
    Ok(items)
}

fn req_str_vec(obj: &Map<String, Value>, key: &str) -> Result<Vec<String>, &'static str> {
    let items = req_array(obj, key)?;
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let Some(s) = item.as_str() else {
            return Err("bad_string_field");
        };
        if s.len() > MAX_STRING {
            return Err("string_budget");
        }
        out.push(s.to_owned());
    }
    Ok(out)
}

fn req_str_map(
    obj: &Map<String, Value>,
    key: &str,
) -> Result<BTreeMap<String, String>, &'static str> {
    let Some(map) = obj.get(key).and_then(Value::as_object) else {
        return Err("bad_object_field");
    };
    if map.len() > MAX_ITEMS {
        return Err("item_budget");
    }
    let mut out = BTreeMap::new();
    for (k, v) in map {
        if k.len() > MAX_STRING {
            return Err("string_budget");
        }
        let Some(s) = v.as_str() else {
            return Err("bad_string_field");
        };
        if s.len() > MAX_STRING {
            return Err("string_budget");
        }
        out.insert(k.clone(), s.to_owned());
    }
    Ok(out)
}

fn req_count_map(
    obj: &Map<String, Value>,
    key: &str,
) -> Result<BTreeMap<String, usize>, &'static str> {
    let Some(map) = obj.get(key).and_then(Value::as_object) else {
        return Err("bad_object_field");
    };
    if map.len() > MAX_ITEMS {
        return Err("item_budget");
    }
    let mut out = BTreeMap::new();
    for (k, v) in map {
        if k.len() > MAX_STRING {
            return Err("string_budget");
        }
        let Some(u) = v.as_u64() else {
            return Err("bad_int_field");
        };
        let count = usize::try_from(u).map_err(|_| "int_range")?;
        out.insert(k.clone(), count);
    }
    Ok(out)
}

fn parse_text_file(value: &Value, name_key: &str) -> Result<TextFileInput, &'static str> {
    let Some(obj) = value.as_object() else {
        return Err("bad_text_file_payload");
    };
    require_keys(obj, &[name_key, "readable", "content"])?;
    Ok(TextFileInput {
        name: req_str(obj, name_key, MAX_STRING)?.to_owned(),
        readable: req_bool(obj, "readable")?,
        content: req_str(obj, "content", MAX_STRING)?.to_owned(),
    })
}

fn parse_manifest(value: &Value) -> Result<ManifestInput, &'static str> {
    let Some(obj) = value.as_object() else {
        return Err("bad_manifest_payload");
    };
    require_keys(obj, &["readable", "content"])?;
    Ok(ManifestInput {
        readable: req_bool(obj, "readable")?,
        content: req_str(obj, "content", MAX_STRING)?.to_owned(),
    })
}

fn parse_page(value: &Value) -> Result<PageInput, &'static str> {
    let Some(obj) = value.as_object() else {
        return Err("bad_page_payload");
    };
    require_keys(
        obj,
        &[
            "folder",
            "page_json_readable",
            "page_json_content",
            "visuals_dir_exists",
            "visuals",
        ],
    )?;
    let raw_visuals = req_array(obj, "visuals")?;
    let mut visuals = Vec::with_capacity(raw_visuals.len());
    for item in raw_visuals {
        visuals.push(parse_text_file(item, "folder")?);
    }
    Ok(PageInput {
        folder: req_str(obj, "folder", MAX_STRING)?.to_owned(),
        page_json_readable: req_bool(obj, "page_json_readable")?,
        page_json_content: req_str(obj, "page_json_content", MAX_STRING)?.to_owned(),
        visuals_dir_exists: req_bool(obj, "visuals_dir_exists")?,
        visuals,
    })
}

fn parse_report_candidate(value: &Value) -> Result<ReportCandidateInput, &'static str> {
    let Some(obj) = value.as_object() else {
        return Err("bad_report_candidate_payload");
    };
    require_keys(obj, &["key", "pages_dir_exists", "pages"])?;
    let raw_pages = req_array(obj, "pages")?;
    let mut pages = Vec::with_capacity(raw_pages.len());
    for item in raw_pages {
        pages.push(parse_page(item)?);
    }
    Ok(ReportCandidateInput {
        key: req_str(obj, "key", MAX_STRING)?.to_owned(),
        pages_dir_exists: req_bool(obj, "pages_dir_exists")?,
        pages,
    })
}

fn parse_filter_occurrence(value: &Value) -> Result<FilterOccurrenceInput, &'static str> {
    let Some(obj) = value.as_object() else {
        return Err("bad_filter_occurrence_payload");
    };
    require_keys(obj, &["worksheet", "field", "class"])?;
    Ok(FilterOccurrenceInput {
        worksheet: req_str(obj, "worksheet", MAX_STRING)?.to_owned(),
        field: req_str(obj, "field", MAX_STRING)?.to_owned(),
        class_name: req_str(obj, "class", MAX_STRING)?.to_owned(),
    })
}

fn parse_source_inventory(value: &Value) -> Result<SourceInventoryInput, &'static str> {
    let Some(obj) = value.as_object() else {
        return Err("bad_source_payload");
    };
    require_keys(
        obj,
        &[
            "sha256",
            "worksheetCount",
            "worksheetNames",
            "dashboardCount",
            "dashboardNames",
            "expectedPageCount",
            "expectedPageNames",
            "calculationCount",
            "calculationNames",
            "calculationKinds",
            "parameterCount",
            "parameterNames",
            "filterOccurrenceCount",
            "filterOccurrences",
        ],
    )?;
    let raw_filters = req_array(obj, "filterOccurrences")?;
    let mut filter_occurrences = Vec::with_capacity(raw_filters.len());
    for item in raw_filters {
        filter_occurrences.push(parse_filter_occurrence(item)?);
    }
    Ok(SourceInventoryInput {
        sha256: req_str(obj, "sha256", MAX_STRING)?.to_owned(),
        worksheet_count: req_usize(obj, "worksheetCount")?,
        worksheet_names: req_str_vec(obj, "worksheetNames")?,
        dashboard_count: req_usize(obj, "dashboardCount")?,
        dashboard_names: req_str_vec(obj, "dashboardNames")?,
        expected_page_count: req_usize(obj, "expectedPageCount")?,
        expected_page_names: req_str_vec(obj, "expectedPageNames")?,
        calculation_count: req_usize(obj, "calculationCount")?,
        calculation_names: req_str_vec(obj, "calculationNames")?,
        calculation_kinds: req_count_map(obj, "calculationKinds")?,
        parameter_count: req_usize(obj, "parameterCount")?,
        parameter_names: req_str_vec(obj, "parameterNames")?,
        filter_occurrence_count: req_usize(obj, "filterOccurrenceCount")?,
        filter_occurrences,
    })
}

fn parse_analyze_case(obj: &Map<String, Value>) -> Result<AnalyzeCaseInput, &'static str> {
    require_keys(
        obj,
        &[
            "protocol",
            "op",
            "source_file",
            "migration_run",
            "source",
            "pbip_files",
            "resolved_pbip_dirs",
            "root_report_folders",
            "report_candidates",
            "tmdl_files",
            "manifest",
        ],
    )?;
    let raw_pbip = req_array(obj, "pbip_files")?;
    let mut pbip_files = Vec::with_capacity(raw_pbip.len());
    for item in raw_pbip {
        pbip_files.push(parse_text_file(item, "filename")?);
    }

    let raw_candidates = req_array(obj, "report_candidates")?;
    let mut report_candidates = Vec::with_capacity(raw_candidates.len());
    for item in raw_candidates {
        report_candidates.push(parse_report_candidate(item)?);
    }

    let raw_tmdl = req_array(obj, "tmdl_files")?;
    let mut tmdl_files = Vec::with_capacity(raw_tmdl.len());
    for item in raw_tmdl {
        tmdl_files.push(parse_text_file(item, "filename")?);
    }

    let Some(source_val) = obj.get("source") else {
        return Err("missing_source");
    };
    let Some(manifest_val) = obj.get("manifest") else {
        return Err("missing_manifest");
    };

    Ok(AnalyzeCaseInput {
        source_file: req_str(obj, "source_file", MAX_STRING)?.to_owned(),
        migration_run: req_str(obj, "migration_run", MAX_STRING)?.to_owned(),
        source: parse_source_inventory(source_val)?,
        pbip_files,
        resolved_pbip_dirs: req_str_map(obj, "resolved_pbip_dirs")?,
        root_report_folders: req_str_vec(obj, "root_report_folders")?,
        report_candidates,
        tmdl_files,
        manifest: parse_manifest(manifest_val)?,
    })
}

fn parse_render_omission(value: &Value) -> Result<RenderOmissionInput, &'static str> {
    let Some(obj) = value.as_object() else {
        return Err("bad_omission_payload");
    };
    require_keys(obj, &["category", "sourceItem", "reason", "evidence"])?;
    Ok(RenderOmissionInput {
        category: req_str(obj, "category", MAX_STRING)?.to_owned(),
        source_item: req_str(obj, "sourceItem", MAX_STRING)?.to_owned(),
        reason: req_str(obj, "reason", MAX_STRING)?.to_owned(),
        evidence: req_str(obj, "evidence", MAX_STRING)?.to_owned(),
    })
}

fn parse_render_case(value: &Value) -> Result<RenderCaseInput, &'static str> {
    let Some(obj) = value.as_object() else {
        return Err("bad_render_case_payload");
    };
    require_keys(
        obj,
        &[
            "sourceFile",
            "worksheetCount",
            "dashboardCount",
            "expectedPageCount",
            "calculationCount",
            "parameterCount",
            "filterOccurrenceCount",
            "visualCount",
            "slicerCount",
            "filterContractEntryCount",
            "matchedExpectedPageCount",
            "representedCalculationCount",
            "unsupportedCalculationCount",
            "unrepresentedCalculationCount",
            "parameterStatusTraceableCount",
            "omissions",
        ],
    )?;
    let raw_omissions = req_array(obj, "omissions")?;
    let mut omissions = Vec::with_capacity(raw_omissions.len());
    for item in raw_omissions {
        omissions.push(parse_render_omission(item)?);
    }
    Ok(RenderCaseInput {
        source_file: req_str(obj, "sourceFile", MAX_STRING)?.to_owned(),
        worksheet_count: req_usize(obj, "worksheetCount")?,
        dashboard_count: req_usize(obj, "dashboardCount")?,
        expected_page_count: req_usize(obj, "expectedPageCount")?,
        calculation_count: req_usize(obj, "calculationCount")?,
        parameter_count: req_usize(obj, "parameterCount")?,
        filter_occurrence_count: req_usize(obj, "filterOccurrenceCount")?,
        visual_count: req_usize(obj, "visualCount")?,
        slicer_count: req_usize(obj, "slicerCount")?,
        filter_contract_entry_count: req_usize(obj, "filterContractEntryCount")?,
        matched_expected_page_count: req_usize(obj, "matchedExpectedPageCount")?,
        represented_calculation_count: req_usize(obj, "representedCalculationCount")?,
        unsupported_calculation_count: req_usize(obj, "unsupportedCalculationCount")?,
        unrepresented_calculation_count: req_usize(obj, "unrepresentedCalculationCount")?,
        parameter_status_traceable_count: req_usize(obj, "parameterStatusTraceableCount")?,
        omissions,
    })
}

fn dispatch(input: &[u8]) -> Result<Value, &'static str> {
    if input.len() > MAX_INPUT_BYTES {
        return Err("input_budget");
    }
    let limits = dataviz_json::Limits {
        max_depth: MAX_JSON_DEPTH,
        max_nodes: MAX_JSON_NODES,
        max_string: MAX_STRING,
        max_number_len: 4400,
    };
    let root = dataviz_json::parse(input, &limits)?;
    let Some(obj) = root.as_object() else {
        return Err("request_not_object");
    };
    if req_str(obj, "protocol", 64)? != PROTOCOL {
        return Err("bad_protocol");
    }
    match req_str(obj, "op", 64)? {
        "analyze_gate0_case" => {
            let case_input = parse_analyze_case(obj)?;
            let report = analyze_gate0_case(&case_input)?;
            Ok(envelope("ok", json!({ "report": report })))
        }
        "render_gate0_markdown" => {
            require_keys(obj, &["protocol", "op", "cases"])?;
            let raw_cases = req_array(obj, "cases")?;
            let mut cases = Vec::with_capacity(raw_cases.len());
            for item in raw_cases {
                cases.push(parse_render_case(item)?);
            }
            let markdown = render_gate0_markdown(&cases);
            Ok(envelope("ok", json!({ "markdown": markdown })))
        }
        _ => Err("unsupported_op"),
    }
}

pub fn run(input: &[u8]) -> Vec<u8> {
    let response = match dispatch(input) {
        Ok(value) => value,
        Err(reason) => envelope("rejected", json!({ "reason": reason })),
    };
    dataviz_response::finish_response(PROTOCOL, &response, MAX_OUTPUT_BYTES)
}
