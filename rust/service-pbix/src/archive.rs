use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use zip::{CompressionMethod, ZipArchive};

use crate::error::{
    MAX_ARCHIVE_BYTES, MAX_ARCHIVE_EXPANDED_BYTES, MAX_ARCHIVE_FILES, MAX_JSON_BYTES,
    MAX_ZIP_DIRECTORY_BYTES, PbixModelError, PbixResult, READ_CHUNK_BYTES,
};
use crate::security::sanitize_json_value;

const EOCD_SIGNATURE: [u8; 4] = [0x50, 0x4b, 0x05, 0x06];
const EOCD_MIN_LEN: usize = 22;
const EOCD_MAX_COMMENT: usize = 65_535;
const ZIP64_EOCD_LOCATOR_SIG: [u8; 4] = [0x50, 0x4b, 0x06, 0x07];
const ZIP64_EOCD_SIG: [u8; 4] = [0x50, 0x4b, 0x06, 0x06];

fn preflight_zip_directory<R: Read + Seek>(stream: &mut R, max_files: usize) -> PbixResult<()> {
    let total_size = stream
        .seek(SeekFrom::End(0))
        .map_err(|_| PbixModelError::invalid("BadZipFile"))?;
    if total_size > MAX_ARCHIVE_BYTES {
        return Err(PbixModelError::budget("output_limit"));
    }
    if total_size < EOCD_MIN_LEN as u64 {
        return Err(PbixModelError::invalid("BadZipFile"));
    }
    let tail_len = total_size.min((EOCD_MIN_LEN + EOCD_MAX_COMMENT) as u64) as usize;
    let tail_start = total_size - tail_len as u64;
    stream
        .seek(SeekFrom::Start(tail_start))
        .map_err(|_| PbixModelError::invalid("BadZipFile"))?;
    let mut tail = vec![0u8; tail_len];
    stream
        .read_exact(&mut tail)
        .map_err(|_| PbixModelError::invalid("BadZipFile"))?;

    let mut eocd_pos: Option<usize> = None;
    let mut idx = tail_len - EOCD_MIN_LEN;
    loop {
        if tail[idx..idx + 4] == EOCD_SIGNATURE {
            let comment_len = u16::from_le_bytes([tail[idx + 20], tail[idx + 21]]) as usize;
            if idx + EOCD_MIN_LEN + comment_len == tail_len {
                eocd_pos = Some(idx);
                break;
            }
        }
        if idx == 0 {
            break;
        }
        idx -= 1;
    }
    let pos = eocd_pos.ok_or_else(|| PbixModelError::invalid("BadZipFile"))?;
    let mut entries_total = u16::from_le_bytes([tail[pos + 10], tail[pos + 11]]) as u64;
    let mut cd_size = u32::from_le_bytes([
        tail[pos + 12],
        tail[pos + 13],
        tail[pos + 14],
        tail[pos + 15],
    ]) as u64;

    if pos >= 20 && tail[pos - 20..pos - 16] == ZIP64_EOCD_LOCATOR_SIG {
        let z64_offset = u64::from_le_bytes([
            tail[pos - 12],
            tail[pos - 11],
            tail[pos - 10],
            tail[pos - 9],
            tail[pos - 8],
            tail[pos - 7],
            tail[pos - 6],
            tail[pos - 5],
        ]);
        if z64_offset.checked_add(56).is_some_and(|e| e <= total_size) {
            stream
                .seek(SeekFrom::Start(z64_offset))
                .map_err(|_| PbixModelError::invalid("BadZipFile"))?;
            let mut z64 = [0u8; 56];
            stream
                .read_exact(&mut z64)
                .map_err(|_| PbixModelError::invalid("BadZipFile"))?;
            if z64[0..4] == ZIP64_EOCD_SIG {
                entries_total = u64::from_le_bytes([
                    z64[32], z64[33], z64[34], z64[35], z64[36], z64[37], z64[38], z64[39],
                ]);
                cd_size = u64::from_le_bytes([
                    z64[40], z64[41], z64[42], z64[43], z64[44], z64[45], z64[46], z64[47],
                ]);
            }
        }
    }

    if entries_total > max_files as u64 || cd_size > MAX_ZIP_DIRECTORY_BYTES {
        return Err(PbixModelError::budget("output_limit"));
    }
    stream
        .seek(SeekFrom::Start(0))
        .map_err(|_| PbixModelError::invalid("BadZipFile"))?;
    Ok(())
}

pub fn open_bounded_archive<'a, R: Read + Seek>(
    stream: &'a mut R,
    _label: &str,
    max_files: usize,
    max_expanded_bytes: u64,
) -> PbixResult<ZipArchive<&'a mut R>> {
    let max_files = max_files.min(MAX_ARCHIVE_FILES);
    let max_expanded = max_expanded_bytes.min(MAX_ARCHIVE_EXPANDED_BYTES);
    preflight_zip_directory(stream, max_files)?;
    let mut archive = ZipArchive::new(stream).map_err(|_| PbixModelError::invalid("BadZipFile"))?;
    if archive.len() > max_files {
        return Err(PbixModelError::budget("output_limit"));
    }
    let mut total_expanded = 0u64;
    for i in 0..archive.len() {
        let entry = archive
            .by_index_raw(i)
            .map_err(|_| PbixModelError::invalid("BadZipFile"))?;
        total_expanded = total_expanded
            .checked_add(entry.size())
            .filter(|&s| s <= max_expanded)
            .ok_or_else(|| PbixModelError::budget("output_limit"))?;
    }
    Ok(archive)
}

pub fn hash_archive<R: Read + Seek>(stream: &mut R) -> PbixResult<String> {
    let size = stream
        .seek(SeekFrom::End(0))
        .map_err(|_| PbixModelError::invalid("IOError"))?;
    if size > MAX_ARCHIVE_BYTES {
        return Err(PbixModelError::budget("output_limit"));
    }
    stream
        .seek(SeekFrom::Start(0))
        .map_err(|_| PbixModelError::invalid("IOError"))?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; READ_CHUNK_BYTES];
    let mut total = 0u64;
    loop {
        let remaining = (MAX_ARCHIVE_BYTES - total) as usize;
        let to_read = buf.len().min(remaining.saturating_add(1));
        let n = stream
            .read(&mut buf[..to_read])
            .map_err(|_| PbixModelError::invalid("IOError"))?;
        if n == 0 {
            break;
        }
        total = total
            .checked_add(n as u64)
            .filter(|&t| t <= MAX_ARCHIVE_BYTES)
            .ok_or_else(|| PbixModelError::budget("output_limit"))?;
        hasher.update(&buf[..n]);
    }
    Ok(hex::encode(hasher.finalize()))
}

pub(crate) fn read_archive_json<R: Read + Seek>(
    archive: &mut ZipArchive<R>,
    index: usize,
) -> PbixResult<Vec<u8>> {
    let mut entry = archive
        .by_index(index)
        .map_err(|_| PbixModelError::invalid("BadZipFile"))?;
    if entry.size() > MAX_JSON_BYTES as u64 {
        return Err(PbixModelError::budget("output_limit"));
    }
    if !matches!(
        entry.compression(),
        CompressionMethod::Stored | CompressionMethod::Deflated
    ) {
        return Err(PbixModelError::invalid("BadZipFile"));
    }
    let mut out = Vec::new();
    let mut buf = [0u8; READ_CHUNK_BYTES];
    loop {
        let n = entry
            .read(&mut buf)
            .map_err(|_| PbixModelError::invalid("BadZipFile"))?;
        if n == 0 {
            break;
        }
        if out.len().saturating_add(n) > MAX_JSON_BYTES {
            return Err(PbixModelError::budget("output_limit"));
        }
        out.extend_from_slice(&buf[..n]);
    }
    Ok(out)
}

pub fn decode_layout_bytes(data: &[u8]) -> PbixResult<(String, &'static str)> {
    if data.starts_with(&[0xff, 0xfe]) || data.starts_with(&[0xfe, 0xff]) {
        let be = data[0] == 0xfe;
        let body = &data[2..];
        if !body.len().is_multiple_of(2) {
            return Err(PbixModelError::invalid("ValueError"));
        }
        let units: Vec<u16> = body
            .as_chunks::<2>()
            .0
            .iter()
            .map(|p| {
                if be {
                    u16::from_be_bytes([p[0], p[1]])
                } else {
                    u16::from_le_bytes([p[0], p[1]])
                }
            })
            .collect();
        let text = String::from_utf16(&units).map_err(|_| PbixModelError::invalid("ValueError"))?;
        return Ok((text, "utf-16-bom"));
    }
    if let Some(body) = data.strip_prefix(&[0xef, 0xbb, 0xbf]) {
        let text = std::str::from_utf8(body).map_err(|_| PbixModelError::invalid("ValueError"))?;
        return Ok((text.to_owned(), "utf-8-sig"));
    }
    let head = &data[..data.len().min(2048)];
    let nulls = head.iter().filter(|&&b| b == 0).count();
    if !head.is_empty() && nulls * 8 > head.len() {
        let even_nulls = head.iter().step_by(2).filter(|&&b| b == 0).count();
        let be = nulls.saturating_sub(even_nulls) < even_nulls;
        if !data.len().is_multiple_of(2) {
            return Err(PbixModelError::invalid("ValueError"));
        }
        let units: Vec<u16> = data
            .as_chunks::<2>()
            .0
            .iter()
            .map(|p| {
                if be {
                    u16::from_be_bytes([p[0], p[1]])
                } else {
                    u16::from_le_bytes([p[0], p[1]])
                }
            })
            .collect();
        let text = String::from_utf16(&units).map_err(|_| PbixModelError::invalid("ValueError"))?;
        return Ok((text, if be { "utf-16-be" } else { "utf-16-le" }));
    }
    let text = std::str::from_utf8(data).map_err(|_| PbixModelError::invalid("ValueError"))?;
    Ok((text.to_owned(), "utf-8"))
}

pub(crate) fn parse_json_text(text: &str) -> PbixResult<Value> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Ok(Value::Object(Map::new()));
    }
    serde_json::from_str(trimmed).map_err(|_| PbixModelError::invalid("ValueError"))
}

pub(crate) fn sanitize_path(source: &Path, workspace_root: Option<&Path>) -> String {
    let file_name = source
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("artifact.pbix");
    let candidate = if let Some(root) = workspace_root
        && let (Ok(abs_src), Ok(abs_root)) = (source.canonicalize(), root.canonicalize())
        && let Ok(rel) = abs_src.strip_prefix(&abs_root)
    {
        rel.to_string_lossy().replace('\\', "/")
    } else {
        file_name.to_owned()
    };
    let clean = candidate
        .trim_start_matches('/')
        .split('/')
        .filter(|part| !part.is_empty() && *part != "." && *part != "..")
        .collect::<Vec<_>>()
        .join("/");
    if clean.is_empty() {
        file_name.to_owned()
    } else {
        clean
    }
}

fn write_python_json_string(text: &str, out: &mut String) {
    out.push('"');
    for ch in text.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{08}' => out.push_str("\\b"),
            '\u{0c}' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                out.push_str(&format!("\\u{:04x}", c as u32));
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

fn write_python_json_value(value: &Value, out: &mut String) {
    match value {
        Value::Null => out.push_str("null"),
        Value::Bool(true) => out.push_str("true"),
        Value::Bool(false) => out.push_str("false"),
        Value::Number(num) => {
            let raw = num.to_string();
            if raw.contains(['.', 'e', 'E']) {
                if let Ok(parsed) = raw.parse::<f64>() {
                    out.push_str(&dataviz_pycompat::float_repr(parsed));
                } else {
                    out.push_str(&raw);
                }
            } else {
                out.push_str(&raw);
            }
        }
        Value::String(s) => write_python_json_string(s, out),
        Value::Array(items) => {
            out.push('[');
            for (idx, item) in items.iter().enumerate() {
                if idx > 0 {
                    out.push_str(", ");
                }
                write_python_json_value(item, out);
            }
            out.push(']');
        }
        Value::Object(map) => {
            out.push('{');
            for (idx, (k, v)) in map.iter().enumerate() {
                if idx > 0 {
                    out.push_str(", ");
                }
                write_python_json_string(k, out);
                out.push_str(": ");
                write_python_json_value(v, out);
            }
            out.push('}');
        }
    }
}

pub fn format_python_json(value: &Value) -> String {
    let mut out = String::new();
    write_python_json_value(value, &mut out);
    out
}

pub fn sanitize_layout(data: &Value) -> PbixResult<Value> {
    let (mut safe, _) = sanitize_json_value(data, "Report/Layout")?;
    if let Some(sections) = safe.get_mut("sections").and_then(Value::as_array_mut) {
        for section in sections {
            if let Some(visuals) = section
                .get_mut("visualContainers")
                .and_then(Value::as_array_mut)
            {
                for visual in visuals {
                    for key in ["config", "query", "dataTransforms", "filters"] {
                        let Some(embedded_str) =
                            visual.get(key).and_then(Value::as_str).map(str::to_owned)
                        else {
                            continue;
                        };
                        if embedded_str.is_empty() {
                            continue;
                        }
                        let Ok(parsed) = serde_json::from_str::<Value>(&embedded_str) else {
                            continue;
                        };
                        let source_label = format!("Report/Layout.{key}");
                        let (sanitized, report) = sanitize_json_value(&parsed, &source_label)?;
                        if report.redactions > 0
                            && let Some(obj) = visual.as_object_mut()
                        {
                            obj.insert(
                                key.to_owned(),
                                Value::String(format_python_json(&sanitized)),
                            );
                        }
                    }
                }
            }
        }
    }
    Ok(safe)
}

pub(crate) fn validate_and_index_members<R: Read + Seek>(
    archive: &mut ZipArchive<R>,
    strict: bool,
) -> PbixResult<(Option<usize>, bool, bool, usize)> {
    let mut layout_idx: Option<usize> = None;
    let mut model_present = false;
    let mut has_definition = false;
    let mut file_count = 0usize;

    for i in 0..archive.len() {
        let entry = archive
            .by_index_raw(i)
            .map_err(|_| PbixModelError::invalid("BadZipFile"))?;
        let raw_name = entry
            .name()
            .map_err(|_| PbixModelError::invalid("BadZipFile"))?
            .into_owned();
        let is_dir = entry.is_dir();
        if !is_dir {
            file_count += 1;
        }
        let normalized = raw_name.replace('\\', "/");
        let trimmed = normalized.trim_end_matches('/');
        let lower = trimmed.to_ascii_lowercase();

        if strict {
            let bad_name = entry.encrypted()
                || trimmed.contains('\0')
                || trimmed.contains(':')
                || trimmed
                    .split('/')
                    .any(|part| matches!(part, "" | "." | ".."))
                || lower == "datamodelschema"
                || (lower == "datamodel"
                    && (raw_name != "DataModel"
                        || entry.size() == 0
                        || !matches!(
                            entry.compression(),
                            CompressionMethod::Stored | CompressionMethod::Deflated
                        )));
            if bad_name {
                return Err(PbixModelError::invalid("Unsupported PBIX member"));
            }
        }

        if lower == "report/layout" {
            if layout_idx.is_some() {
                return Err(PbixModelError::invalid("Duplicate report layout"));
            }
            layout_idx = Some(i);
        } else if lower == "datamodel" {
            if model_present {
                return Err(PbixModelError::invalid("Duplicate data model"));
            }
            model_present = true;
        } else if lower.starts_with("report/definition/") {
            has_definition = true;
        }
    }

    Ok((layout_idx, model_present, has_definition, file_count))
}
