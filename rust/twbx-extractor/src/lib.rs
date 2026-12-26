use serde_json::{Map, Value, json};
use std::collections::{HashMap, HashSet};

pub const PROTOCOL: &str = "dataviz.twbx_extractor.v1";
pub const MAX_INPUT_BYTES: usize = 16 * 1024 * 1024;
pub const MAX_OUTPUT_BYTES: usize = 16 * 1024 * 1024;
pub const MAX_JSON_DEPTH: usize = 64;
pub const MAX_JSON_NODES: usize = 1_500_000;
pub const MAX_STRING: usize = 1024 * 1024;
pub const MAX_ENTRIES: usize = 100_000;
pub const DEFAULT_MAX_ARCHIVE_BYTES: u64 = 1_073_741_824;
pub const DEFAULT_MAX_MEMBERS: usize = 10_000;
pub const DEFAULT_MAX_TWB_BYTES: i64 = 67_108_864;
pub const DEFAULT_MAX_FILE_BYTES: i64 = 524_288_000;
pub const DEFAULT_MAX_SELECTIVE_TOTAL_BYTES: i64 = 1_073_741_824;

const WINDOWS_RESERVED_NAMES: [&str; 32] = [
    "AUX",
    "CON",
    "CONIN$",
    "CONOUT$",
    "NUL",
    "PRN",
    "COM0",
    "COM1",
    "COM2",
    "COM3",
    "COM4",
    "COM5",
    "COM6",
    "COM7",
    "COM8",
    "COM9",
    "COM\u{00b9}",
    "COM\u{00b2}",
    "COM\u{00b3}",
    "LPT0",
    "LPT1",
    "LPT2",
    "LPT3",
    "LPT4",
    "LPT5",
    "LPT6",
    "LPT7",
    "LPT8",
    "LPT9",
    "LPT\u{00b9}",
    "LPT\u{00b2}",
    "LPT\u{00b3}",
];

struct Entry<'a> {
    filename: &'a str,
    external_attr: u64,
    file_size: u64,
    compress_size: u64,
    is_dir: bool,
}

struct ValidatedEntry {
    index: usize,
    relative_path: String,
    is_dir: bool,
    file_size: u64,
    compress_size: u64,
}

enum OracleFail {
    ValueError(String),
    FileNotFoundError(String),
}

fn envelope(status: &str, extra: Value) -> Value {
    let mut base = json!({"protocol": PROTOCOL, "status": status});
    if let (Some(target), Value::Object(fields)) = (base.as_object_mut(), extra) {
        target.extend(fields);
    }
    base
}

fn oracle_error(err: OracleFail) -> Value {
    let (class, message) = match err {
        OracleFail::ValueError(msg) => ("ValueError", msg),
        OracleFail::FileNotFoundError(msg) => ("FileNotFoundError", msg),
    };
    envelope(
        "oracle_error",
        json!({
            "class": class,
            "message": message,
        }),
    )
}

fn require_keys(obj: &Map<String, Value>, allowed: &[&str]) -> Result<(), &'static str> {
    if obj.len() != allowed.len() || !allowed.iter().all(|k| obj.contains_key(*k)) {
        return Err("bad_request_keys");
    }
    Ok(())
}

fn req_str<'a>(obj: &'a Map<String, Value>, key: &str) -> Result<&'a str, &'static str> {
    let Some(Value::String(s)) = obj.get(key) else {
        return Err("bad_str_field");
    };
    if s.len() > MAX_STRING {
        return Err("string_budget");
    }
    Ok(s.as_str())
}

fn req_bool(obj: &Map<String, Value>, key: &str) -> Result<bool, &'static str> {
    obj.get(key)
        .and_then(Value::as_bool)
        .ok_or("bad_bool_field")
}

fn req_i64(obj: &Map<String, Value>, key: &str) -> Result<i64, &'static str> {
    obj.get(key).and_then(Value::as_i64).ok_or("bad_int_field")
}

fn req_u64(obj: &Map<String, Value>, key: &str) -> Result<u64, &'static str> {
    obj.get(key).and_then(Value::as_u64).ok_or("bad_uint_field")
}

fn req_finite_f64(obj: &Map<String, Value>, key: &str) -> Result<f64, &'static str> {
    let Some(val) = obj.get(key).and_then(Value::as_f64) else {
        return Err("bad_float_field");
    };
    if !val.is_finite() {
        return Err("non_finite_float");
    }
    Ok(val)
}

fn req_str_list<'a>(obj: &'a Map<String, Value>, key: &str) -> Result<Vec<&'a str>, &'static str> {
    let Some(Value::Array(items)) = obj.get(key) else {
        return Err("bad_list_field");
    };
    if items.len() > MAX_ENTRIES {
        return Err("entries_budget");
    }
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let Some(s) = item.as_str() else {
            return Err("bad_str_field");
        };
        if s.len() > MAX_STRING || s.contains('\0') {
            return Err("string_budget");
        }
        out.push(s);
    }
    Ok(out)
}

fn is_windows_reserved_part(part: &str) -> bool {
    let stem = part
        .split('.')
        .next()
        .unwrap_or("")
        .split(':')
        .next()
        .unwrap_or("")
        .trim_end_matches(' ')
        .to_uppercase();
    WINDOWS_RESERVED_NAMES.contains(&stem.as_str())
}

fn is_symlink_attr(external_attr: u64) -> bool {
    ((external_attr >> 16) & 0o170000) == 0o120000
}

fn has_unsafe_windows_part(member: &str) -> bool {
    if member.is_empty() || member.contains('\0') || member.contains(':') {
        return true;
    }
    for part in member.split(['/', '\\']) {
        if part.is_empty() || part == "." || part == ".." {
            continue;
        }
        if part.ends_with('.') || part.ends_with(' ') || is_windows_reserved_part(part) {
            return true;
        }
    }
    false
}

fn resolve_member_relative(member: &str) -> Result<Vec<&str>, OracleFail> {
    if member.starts_with('/') || member.starts_with('\\') {
        return Err(OracleFail::ValueError(format!(
            "Ruta de extracción maliciosa detectada / Ruta insegura dentro del TWBX: {member} (Zip Slip)"
        )));
    }
    let mut parts: Vec<&str> = Vec::new();
    for seg in member.split(['/', '\\']) {
        if seg.is_empty() || seg == "." {
            continue;
        }
        if seg == ".." {
            if parts.pop().is_none() {
                return Err(OracleFail::ValueError(format!(
                    "Ruta de extracción maliciosa detectada / Ruta insegura dentro del TWBX: {member} (Zip Slip)"
                )));
            }
        } else {
            parts.push(seg);
        }
    }
    Ok(parts)
}

fn parse_entries<'a>(obj: &'a Map<String, Value>) -> Result<Vec<Entry<'a>>, &'static str> {
    let Some(Value::Array(items)) = obj.get("entries") else {
        return Err("bad_entries_field");
    };
    if items.len() > MAX_ENTRIES {
        return Err("entries_budget");
    }
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let Some(entry_obj) = item.as_object() else {
            return Err("bad_entry_item");
        };
        require_keys(
            entry_obj,
            &[
                "filename",
                "external_attr",
                "file_size",
                "compress_size",
                "is_dir",
            ],
        )?;
        out.push(Entry {
            filename: req_str(entry_obj, "filename")?,
            external_attr: req_u64(entry_obj, "external_attr")?,
            file_size: req_u64(entry_obj, "file_size")?,
            compress_size: req_u64(entry_obj, "compress_size")?,
            is_dir: req_bool(entry_obj, "is_dir")?,
        });
    }
    Ok(out)
}

fn check_archive_and_members(
    entries_len: usize,
    archive_size: u64,
    max_archive_bytes: i64,
    max_members: i64,
) -> Result<(), OracleFail> {
    if max_archive_bytes < 0 || archive_size > (max_archive_bytes as u64) {
        return Err(OracleFail::ValueError(format!(
            "Límite de tamaño del archivo TWBX superado. Límite: {max_archive_bytes} bytes, Requerido: {archive_size} bytes."
        )));
    }
    if max_members < 0 || (entries_len as u128) > (max_members as u128) {
        return Err(OracleFail::ValueError(format!(
            "Límite de miembros del archivo TWBX superado. Límite: {max_members}, Requerido: {entries_len}."
        )));
    }
    Ok(())
}

fn check_ratio(
    uncompressed: u128,
    compressed_basis: u128,
    max_ratio: f64,
    max_ratio_text: &str,
) -> Result<(), OracleFail> {
    if uncompressed > 0 {
        if compressed_basis == 0 || max_ratio < 0.0 {
            return Err(OracleFail::ValueError(format!(
                "Ratio de expansión anormal detectado (posible Zip Bomb). Ratio: inf, Límite: {max_ratio_text}"
            )));
        }
        let ratio = (uncompressed as f64) / (compressed_basis as f64);
        if ratio > max_ratio {
            return Err(OracleFail::ValueError(format!(
                "Ratio de expansión anormal detectado (posible Zip Bomb). Ratio: {ratio:.2}, Límite: {max_ratio_text}"
            )));
        }
    }
    Ok(())
}

fn validate_entries(
    entries: &[Entry<'_>],
    is_windows: bool,
) -> Result<(Vec<ValidatedEntry>, usize), OracleFail> {
    let mut extracted_files: HashSet<String> = HashSet::with_capacity(entries.len());
    let mut validated: Vec<ValidatedEntry> = Vec::with_capacity(entries.len());
    let mut twb_index: Option<usize> = None;

    for (index, entry) in entries.iter().enumerate() {
        let member = entry.filename;
        if is_symlink_attr(entry.external_attr) || has_unsafe_windows_part(member) {
            return Err(OracleFail::ValueError(format!(
                "Ruta de extracción insegura dentro del TWBX: {member}"
            )));
        }
        let rel_parts = resolve_member_relative(member)?;
        let is_dir = entry.is_dir || member.ends_with('/') || member.ends_with('\\');
        if !is_dir && rel_parts.is_empty() {
            return Err(OracleFail::ValueError(format!(
                "Ruta de extracción insegura dentro del TWBX: {member}"
            )));
        }
        let relative_path = rel_parts.join("/");
        if !is_dir {
            let collision_key = if is_windows {
                dataviz_pycompat::py_lower(&relative_path)
            } else {
                relative_path.clone()
            };
            if !extracted_files.insert(collision_key) {
                return Err(OracleFail::ValueError(format!(
                    "Ruta de extracción duplicada dentro del TWBX: {member}"
                )));
            }
            if member.to_lowercase().ends_with(".twb") {
                twb_index = Some(index);
            }
        }
        validated.push(ValidatedEntry {
            index,
            relative_path,
            is_dir,
            file_size: entry.file_size,
            compress_size: entry.compress_size,
        });
    }

    let Some(twb_idx) = twb_index else {
        return Err(OracleFail::FileNotFoundError(
            "No se encontró ningún archivo .twb principal en el paquete .twbx".to_string(),
        ));
    };
    Ok((validated, twb_idx))
}

fn plan_extract(
    entries: &[Entry<'_>],
    is_windows: bool,
    archive_size: u64,
    max_size_bytes: i64,
    max_ratio: f64,
    max_ratio_text: &str,
) -> Result<Value, OracleFail> {
    check_archive_and_members(
        entries.len(),
        archive_size,
        DEFAULT_MAX_ARCHIVE_BYTES as i64,
        DEFAULT_MAX_MEMBERS as i64,
    )?;

    let mut total_uncompressed_size: u128 = 0;
    let mut total_compressed_size: u128 = 0;
    for entry in entries {
        total_uncompressed_size =
            total_uncompressed_size.saturating_add(u128::from(entry.file_size));
        total_compressed_size =
            total_compressed_size.saturating_add(u128::from(entry.compress_size));
    }

    if max_size_bytes < 0 || total_uncompressed_size > (max_size_bytes as u128) {
        return Err(OracleFail::ValueError(format!(
            "Límite de tamaño descomprimido superado. Límite: {max_size_bytes} bytes, Requerido: {total_uncompressed_size} bytes."
        )));
    }

    let compressed_basis = if archive_size > 0 {
        u128::from(archive_size)
    } else {
        total_compressed_size
    };
    check_ratio(
        total_uncompressed_size,
        compressed_basis,
        max_ratio,
        max_ratio_text,
    )?;

    let (validated, twb_idx) = validate_entries(entries, is_windows)?;
    let twb_rel = validated[twb_idx].relative_path.clone();
    let plan: Vec<Value> = validated
        .into_iter()
        .map(|item| {
            json!({
                "index": item.index,
                "relative_path": item.relative_path,
                "is_dir": item.is_dir,
            })
        })
        .collect();

    let total_uncompressed_u64 = u64::try_from(total_uncompressed_size).unwrap_or(u64::MAX);
    let total_compressed_u64 = u64::try_from(total_compressed_size).unwrap_or(u64::MAX);

    Ok(envelope(
        "ok",
        json!({
            "twb_relative_path": twb_rel,
            "total_uncompressed_size": total_uncompressed_u64,
            "total_compressed_size": total_compressed_u64,
            "plan": plan,
        }),
    ))
}

fn check_file_limit(file_size: u64, limit: i64) -> Result<(), OracleFail> {
    if limit < 0 || u128::from(file_size) > (limit as u128) {
        return Err(OracleFail::ValueError(format!(
            "Límite de tamaño descomprimido por archivo superado. Límite: {limit} bytes, Requerido: {file_size} bytes."
        )));
    }
    Ok(())
}

fn check_total_limit(total_size: u128, limit: i64) -> Result<(), OracleFail> {
    if limit < 0 || total_size > (limit as u128) {
        return Err(OracleFail::ValueError(format!(
            "Límite de tamaño descomprimido superado. Límite: {limit} bytes, Requerido: {total_size} bytes."
        )));
    }
    Ok(())
}

struct SelectiveBudgets<'a> {
    is_windows: bool,
    archive_size: u64,
    max_archive_bytes: i64,
    max_members: i64,
    max_twb_bytes: i64,
    max_file_bytes: i64,
    max_total_bytes: i64,
    max_ratio: f64,
    max_ratio_text: &'a str,
}

fn plan_selective_twb(
    entries: &[Entry<'_>],
    budgets: &SelectiveBudgets<'_>,
) -> Result<Value, OracleFail> {
    check_archive_and_members(
        entries.len(),
        budgets.archive_size,
        budgets.max_archive_bytes,
        budgets.max_members,
    )?;
    let (validated, twb_idx) = validate_entries(entries, budgets.is_windows)?;
    let twb = &validated[twb_idx];
    let effective_file_limit = budgets.max_twb_bytes.min(budgets.max_file_bytes);
    check_file_limit(twb.file_size, effective_file_limit)?;
    check_total_limit(u128::from(twb.file_size), budgets.max_total_bytes)?;
    let basis = if twb.compress_size > 0 {
        u128::from(twb.compress_size)
    } else {
        u128::from(budgets.archive_size)
    };
    check_ratio(
        u128::from(twb.file_size),
        basis,
        budgets.max_ratio,
        budgets.max_ratio_text,
    )?;
    Ok(envelope(
        "ok",
        json!({
            "twb_index": twb.index,
            "twb_relative_path": twb.relative_path,
            "twb_file_size": twb.file_size,
            "twb_compress_size": twb.compress_size,
        }),
    ))
}

fn plan_selective_members(
    entries: &[Entry<'_>],
    referenced_paths: &[&str],
    budgets: &SelectiveBudgets<'_>,
) -> Result<Value, OracleFail> {
    check_archive_and_members(
        entries.len(),
        budgets.archive_size,
        budgets.max_archive_bytes,
        budgets.max_members,
    )?;
    let (validated, twb_idx) = validate_entries(entries, budgets.is_windows)?;
    let twb = &validated[twb_idx];

    let mut exact_map: HashMap<&str, usize> = HashMap::new();
    let mut ci_map: HashMap<String, Vec<usize>> = HashMap::new();
    for item in &validated {
        if item.is_dir {
            continue;
        }
        exact_map.insert(item.relative_path.as_str(), item.index);
        ci_map
            .entry(dataviz_pycompat::py_lower(&item.relative_path))
            .or_default()
            .push(item.index);
    }

    let mut selected_indices: HashSet<usize> = HashSet::new();
    for raw_ref in referenced_paths {
        if has_unsafe_windows_part(raw_ref) {
            continue;
        }
        let Ok(parts) = resolve_member_relative(raw_ref) else {
            continue;
        };
        if parts.is_empty() {
            continue;
        }
        let normalized = parts.join("/");
        if let Some(&idx) = exact_map.get(normalized.as_str()) {
            if idx != twb_idx {
                selected_indices.insert(idx);
            }
            continue;
        }
        let lowered = dataviz_pycompat::py_lower(&normalized);
        if let Some(candidates) = ci_map.get(&lowered)
            && candidates.len() == 1
            && candidates[0] != twb_idx
        {
            selected_indices.insert(candidates[0]);
        }
    }

    check_file_limit(twb.file_size, budgets.max_file_bytes)?;
    let twb_basis = if twb.compress_size > 0 {
        u128::from(twb.compress_size)
    } else {
        u128::from(budgets.archive_size)
    };
    check_ratio(
        u128::from(twb.file_size),
        twb_basis,
        budgets.max_ratio,
        budgets.max_ratio_text,
    )?;

    let mut selected_uncompressed: u128 = u128::from(twb.file_size);
    let mut selected_compressed: u128 = u128::from(twb.compress_size);
    let mut plan: Vec<Value> = Vec::with_capacity(selected_indices.len());

    for item in &validated {
        if !selected_indices.contains(&item.index) {
            continue;
        }
        check_file_limit(item.file_size, budgets.max_file_bytes)?;
        let item_basis = if item.compress_size > 0 {
            u128::from(item.compress_size)
        } else {
            u128::from(budgets.archive_size)
        };
        check_ratio(
            u128::from(item.file_size),
            item_basis,
            budgets.max_ratio,
            budgets.max_ratio_text,
        )?;
        selected_uncompressed = selected_uncompressed.saturating_add(u128::from(item.file_size));
        selected_compressed = selected_compressed.saturating_add(u128::from(item.compress_size));
        plan.push(json!({
            "index": item.index,
            "relative_path": item.relative_path,
            "is_dir": false,
        }));
    }

    check_total_limit(selected_uncompressed, budgets.max_total_bytes)?;
    let total_basis = if selected_compressed > 0 {
        selected_compressed
    } else {
        u128::from(budgets.archive_size)
    };
    check_ratio(
        selected_uncompressed,
        total_basis,
        budgets.max_ratio,
        budgets.max_ratio_text,
    )?;

    let total_uncompressed_u64 = u64::try_from(selected_uncompressed).unwrap_or(u64::MAX);
    let total_compressed_u64 = u64::try_from(selected_compressed).unwrap_or(u64::MAX);

    Ok(envelope(
        "ok",
        json!({
            "twb_relative_path": twb.relative_path,
            "total_uncompressed_size": total_uncompressed_u64,
            "total_compressed_size": total_compressed_u64,
            "plan": plan,
        }),
    ))
}

fn execute(input: &[u8]) -> Result<Value, &'static str> {
    if input.len() > MAX_INPUT_BYTES {
        return Err("input_budget");
    }
    let limits = dataviz_json::Limits {
        max_depth: MAX_JSON_DEPTH,
        max_nodes: MAX_JSON_NODES,
        max_string: MAX_STRING,
        max_number_len: 4400,
    };
    let value = dataviz_json::parse(input, &limits)?;
    let Some(obj) = value.as_object() else {
        return Err("bad_request");
    };
    if obj.get("protocol").and_then(Value::as_str) != Some(PROTOCOL) {
        return Err("protocol_mismatch");
    }
    let Some(op) = obj.get("op").and_then(Value::as_str) else {
        return Err("missing_op");
    };
    match op {
        "plan_extract" => {
            require_keys(
                obj,
                &[
                    "protocol",
                    "op",
                    "output_dir",
                    "is_windows",
                    "archive_size",
                    "max_size_bytes",
                    "max_ratio",
                    "max_ratio_text",
                    "entries",
                ],
            )?;
            let output_dir = req_str(obj, "output_dir")?;
            if output_dir.is_empty() || output_dir.contains('\0') {
                return Err("bad_output_dir");
            }
            let is_windows = req_bool(obj, "is_windows")?;
            let archive_size = req_u64(obj, "archive_size")?;
            let max_size_bytes = req_i64(obj, "max_size_bytes")?;
            let max_ratio = req_finite_f64(obj, "max_ratio")?;
            let max_ratio_text = req_str(obj, "max_ratio_text")?;
            if max_ratio_text.is_empty() || max_ratio_text.contains('\0') {
                return Err("bad_max_ratio_text");
            }
            let entries = parse_entries(obj)?;
            Ok(
                match plan_extract(
                    &entries,
                    is_windows,
                    archive_size,
                    max_size_bytes,
                    max_ratio,
                    max_ratio_text,
                ) {
                    Ok(resp) => resp,
                    Err(err) => oracle_error(err),
                },
            )
        }
        "plan_selective_twb" => {
            require_keys(
                obj,
                &[
                    "protocol",
                    "op",
                    "output_dir",
                    "is_windows",
                    "archive_size",
                    "max_archive_bytes",
                    "max_members",
                    "max_twb_bytes",
                    "max_file_bytes",
                    "max_total_bytes",
                    "max_ratio",
                    "max_ratio_text",
                    "entries",
                ],
            )?;
            let output_dir = req_str(obj, "output_dir")?;
            if output_dir.is_empty() || output_dir.contains('\0') {
                return Err("bad_output_dir");
            }
            let is_windows = req_bool(obj, "is_windows")?;
            let archive_size = req_u64(obj, "archive_size")?;
            let max_archive_bytes = req_i64(obj, "max_archive_bytes")?;
            let max_members = req_i64(obj, "max_members")?;
            let max_twb_bytes = req_i64(obj, "max_twb_bytes")?;
            let max_file_bytes = req_i64(obj, "max_file_bytes")?;
            let max_total_bytes = req_i64(obj, "max_total_bytes")?;
            let max_ratio = req_finite_f64(obj, "max_ratio")?;
            let max_ratio_text = req_str(obj, "max_ratio_text")?;
            if max_ratio_text.is_empty() || max_ratio_text.contains('\0') {
                return Err("bad_max_ratio_text");
            }
            let entries = parse_entries(obj)?;
            let budgets = SelectiveBudgets {
                is_windows,
                archive_size,
                max_archive_bytes,
                max_members,
                max_twb_bytes,
                max_file_bytes,
                max_total_bytes,
                max_ratio,
                max_ratio_text,
            };
            Ok(match plan_selective_twb(&entries, &budgets) {
                Ok(resp) => resp,
                Err(err) => oracle_error(err),
            })
        }
        "plan_selective_members" => {
            require_keys(
                obj,
                &[
                    "protocol",
                    "op",
                    "output_dir",
                    "is_windows",
                    "archive_size",
                    "max_archive_bytes",
                    "max_members",
                    "max_file_bytes",
                    "max_total_bytes",
                    "max_ratio",
                    "max_ratio_text",
                    "referenced_paths",
                    "entries",
                ],
            )?;
            let output_dir = req_str(obj, "output_dir")?;
            if output_dir.is_empty() || output_dir.contains('\0') {
                return Err("bad_output_dir");
            }
            let is_windows = req_bool(obj, "is_windows")?;
            let archive_size = req_u64(obj, "archive_size")?;
            let max_archive_bytes = req_i64(obj, "max_archive_bytes")?;
            let max_members = req_i64(obj, "max_members")?;
            let max_file_bytes = req_i64(obj, "max_file_bytes")?;
            let max_total_bytes = req_i64(obj, "max_total_bytes")?;
            let max_ratio = req_finite_f64(obj, "max_ratio")?;
            let max_ratio_text = req_str(obj, "max_ratio_text")?;
            if max_ratio_text.is_empty() || max_ratio_text.contains('\0') {
                return Err("bad_max_ratio_text");
            }
            let referenced_paths = req_str_list(obj, "referenced_paths")?;
            let entries = parse_entries(obj)?;
            let budgets = SelectiveBudgets {
                is_windows,
                archive_size,
                max_archive_bytes,
                max_members,
                max_twb_bytes: max_file_bytes,
                max_file_bytes,
                max_total_bytes,
                max_ratio,
                max_ratio_text,
            };
            Ok(
                match plan_selective_members(&entries, &referenced_paths, &budgets) {
                    Ok(resp) => resp,
                    Err(err) => oracle_error(err),
                },
            )
        }
        _ => Err("unsupported_op"),
    }
}

pub fn run(input: &[u8]) -> Vec<u8> {
    let response = match execute(input) {
        Ok(value) => value,
        Err(reason) => envelope("rejected", json!({"reason": reason})),
    };
    dataviz_response::finish_response(PROTOCOL, &response, MAX_OUTPUT_BYTES)
}
