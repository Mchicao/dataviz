use dataviz_pycompat::{py_lower, py_upper, strip as py_strip};

use std::collections::HashSet;

const WINDOWS_RESERVED_NAMES: [&str; 22] = [
    "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
    "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
];

#[derive(Clone, Copy)]
pub enum DeclaredSize {
    Valid(i128),
    NotInteger,
}

pub struct FileMeta {
    pub filename: String,
    pub content_type: String,
    pub size: i64,
}

pub enum BatchEntry<'a> {
    Malformed,
    Item {
        filename: Option<&'a str>,
        content_type: Option<&'a str>,
        declared_size: DeclaredSize,
    },
}

fn is_windows_reserved_name(stem: &str) -> bool {
    WINDOWS_RESERVED_NAMES.contains(&stem)
}

fn is_windows_drive_prefix(cleaned: &str) -> bool {
    let bytes = cleaned.as_bytes();
    bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':'
}

fn sanitize_relative_path(path: &str) -> Result<String, ()> {
    if path.contains('\0') {
        return Err(());
    }
    let raw_path = py_strip(path);
    if raw_path.is_empty() {
        return Err(());
    }
    let raw_bytes = raw_path.as_bytes();
    if raw_bytes.starts_with(b"\\\\")
        || (raw_bytes.len() >= 2 && raw_bytes[0] == b'\x2f' && raw_bytes[1] == b'\x2f')
    {
        return Err(());
    }
    let cleaned = raw_path.replace('\\', "\x2f");
    if cleaned.starts_with('\x2f') || is_windows_drive_prefix(&cleaned) {
        return Err(());
    }
    let mut parts: Vec<&str> = Vec::new();
    for part in cleaned.split('\x2f') {
        if part.is_empty() || part == "." {
            continue;
        }
        if part == ".." || part.contains(':') {
            return Err(());
        }
        let stem = py_upper(part.split('.').next().unwrap_or("").trim_end_matches(' '));
        if is_windows_reserved_name(&stem) {
            return Err(());
        }
        parts.push(part);
    }
    Ok(parts.join("\x2f"))
}

pub fn validate_filename(filename: Option<&str>, max_length: i128) -> Result<String, String> {
    let Some(raw) = filename else {
        return Err("Upload filename must not be empty.".to_string());
    };
    let cleaned = py_strip(raw);
    if cleaned.is_empty() {
        return Err("Upload filename must not be empty.".to_string());
    }
    let Ok(safe) = sanitize_relative_path(cleaned) else {
        return Err("Upload filename failed traversal hardening.".to_string());
    };
    if safe.contains('\x2f') {
        return Err("Upload filename must not contain path separators.".to_string());
    }
    if (safe.len() as i128) > max_length {
        return Err(format!(
            "Upload filename exceeds maximum length of {max_length} bytes."
        ));
    }
    Ok(safe)
}

pub fn normalize_content_type(content_type: Option<&str>) -> Result<String, String> {
    let Some(raw) = content_type else {
        return Err("Content-Type must not be empty.".to_string());
    };
    if py_strip(raw).is_empty() {
        return Err("Content-Type must not be empty.".to_string());
    }
    if raw.contains('\0') || raw.contains('\r') || raw.contains('\n') {
        return Err("Control characters in Content-Type are forbidden.".to_string());
    }
    let head = raw.split(';').next().unwrap_or("");
    Ok(py_lower(py_strip(head)))
}

fn validate_file_metadata_with_set(
    filename: Option<&str>,
    content_type: Option<&str>,
    declared_size: DeclaredSize,
    allowed: &HashSet<String>,
    max_individual_size: i128,
    max_filename_length: i128,
) -> Result<FileMeta, String> {
    let safe_name = validate_filename(filename, max_filename_length)?;
    let normalized_ct = normalize_content_type(content_type)?;
    if !allowed.contains(&normalized_ct) {
        return Err("Content-Type is not permitted by upload policy.".to_string());
    }
    let DeclaredSize::Valid(size_val) = declared_size else {
        return Err("Declared upload size must be an integer.".to_string());
    };
    if size_val < -1 {
        return Err("Declared upload size is invalid.".to_string());
    }
    if size_val > max_individual_size {
        return Err(format!(
            "Upload exceeds per-file size limit of {max_individual_size} bytes."
        ));
    }
    let size = i64::try_from(size_val)
        .map_err(|_| "Declared upload size is outside supported range.".to_string())?;
    Ok(FileMeta {
        filename: safe_name,
        content_type: normalized_ct,
        size,
    })
}

pub fn validate_file_metadata(
    filename: Option<&str>,
    content_type: Option<&str>,
    declared_size: DeclaredSize,
    allowed_content_types: &[&str],
    max_individual_size: i128,
    max_filename_length: i128,
) -> Result<FileMeta, String> {
    let allowed: HashSet<String> = allowed_content_types
        .iter()
        .map(|item| py_lower(py_strip(item)))
        .collect();
    validate_file_metadata_with_set(
        filename,
        content_type,
        declared_size,
        &allowed,
        max_individual_size,
        max_filename_length,
    )
}

pub fn validate_batch(
    entries: &[BatchEntry<'_>],
    allowed_content_types: &[&str],
    max_individual_size: i128,
    max_total_size: i128,
    max_file_count: i128,
    max_filename_length: i128,
) -> Result<Vec<FileMeta>, String> {
    let allowed: HashSet<String> = allowed_content_types
        .iter()
        .map(|item| py_lower(py_strip(item)))
        .collect();
    let mut accepted = Vec::with_capacity(entries.len());
    let mut total: i128 = 0;

    for (index, entry) in entries.iter().enumerate() {
        let BatchEntry::Item {
            filename,
            content_type,
            declared_size,
        } = entry
        else {
            return Err(format!("Upload entry {index} is malformed."));
        };
        let meta = validate_file_metadata_with_set(
            *filename,
            *content_type,
            *declared_size,
            &allowed,
            max_individual_size,
            max_filename_length,
        )?;
        if meta.size >= 0 {
            total = total.saturating_add(i128::from(meta.size));
            if total > max_total_size {
                return Err(format!(
                    "Upload batch exceeds total size limit of {max_total_size} bytes."
                ));
            }
        }
        accepted.push(meta);
        if (accepted.len() as i128) > max_file_count {
            return Err(format!(
                "Upload batch exceeds file count limit of {max_file_count}."
            ));
        }
    }

    Ok(accepted)
}

pub fn validate_stream_bounds(max_bytes: i128, chunk_size: i128) -> Result<(), String> {
    if max_bytes < 0 {
        return Err("max_bytes must not be negative.".to_string());
    }
    if chunk_size <= 0 {
        return Err("chunk_size must be positive.".to_string());
    }
    Ok(())
}
