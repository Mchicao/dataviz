use dataviz_pycompat::{py_lower, strip as py_strip};

const WINDOWS_RESERVED_NAMES: [&str; 22] = [
    "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
    "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
];

pub struct ZipEntry<'a> {
    pub filename: &'a str,
    pub external_attr: u64,
    pub file_size: u64,
    pub compress_size: u64,
}

fn is_windows_reserved_name(stem: &str) -> bool {
    WINDOWS_RESERVED_NAMES.contains(&stem)
}

fn is_windows_drive_prefix(cleaned: &str) -> bool {
    let bytes = cleaned.as_bytes();
    bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':'
}

pub fn sanitize_relative_path(path: Option<&str>) -> Result<String, String> {
    let Some(path) = path else {
        return Err("Path must not be empty.".to_string());
    };
    let raw_path = py_strip(path);
    if raw_path.is_empty() {
        return Err("Path must not be empty.".to_string());
    }
    if path.contains('\0') {
        return Err("Null bytes in path are forbidden.".to_string());
    }
    let raw_bytes = raw_path.as_bytes();
    if raw_bytes.starts_with(b"\\\\")
        || (raw_bytes.len() >= 2 && raw_bytes[0] == b'/' && raw_bytes[1] == b'/')
    {
        return Err("UNC and device paths are forbidden.".to_string());
    }
    let cleaned = raw_path.replace('\\', "/");
    if cleaned.starts_with('/') || is_windows_drive_prefix(&cleaned) {
        return Err("Absolute paths are forbidden.".to_string());
    }
    let mut parts: Vec<&str> = Vec::new();
    for part in cleaned.split('/') {
        if part.is_empty() || part == "." {
            continue;
        }
        if part == ".." {
            return Err("Directory traversal ('..') is forbidden.".to_string());
        }
        if part.contains(':') {
            return Err("Alternate Data Streams (':') in path are forbidden.".to_string());
        }
        let stem = part
            .split('.')
            .next()
            .unwrap_or("")
            .trim_end_matches(' ')
            .to_ascii_uppercase();
        if is_windows_reserved_name(&stem) {
            return Err(format!("Reserved device name '{part}' is forbidden."));
        }
        parts.push(part);
    }
    Ok(parts.join("/"))
}

fn parse_unc_anchor(rest: &str) -> (String, &str) {
    let trimmed = rest.trim_start_matches('/');
    let mut segs = trimmed.splitn(3, '/');
    let server = py_lower(segs.next().unwrap_or(""));
    let share = py_lower(segs.next().unwrap_or(""));
    let tail = segs.next().unwrap_or("");
    (format!("unc:{server}/{share}"), tail)
}

fn normalize_path(path: &str, is_windows: bool) -> (String, Vec<String>) {
    let normalized = if is_windows {
        path.replace('\\', "/")
    } else {
        path.to_string()
    };
    let (anchor, tail): (String, &str) = if is_windows {
        let b = normalized.as_bytes();
        if b.len() >= 4 && b[0] == b'/' && b[1] == b'/' && b[2] == b'?' && b[3] == b'/' {
            let after_prefix = &normalized[4..];
            if after_prefix
                .as_bytes()
                .get(..4)
                .is_some_and(|prefix| prefix.eq_ignore_ascii_case(b"UNC/"))
            {
                parse_unc_anchor(&after_prefix[4..])
            } else if is_windows_drive_prefix(after_prefix) {
                let drive = (after_prefix.as_bytes()[0] as char).to_ascii_lowercase();
                (format!("drive:{drive}:"), &after_prefix[2..])
            } else if let Some(stripped) = after_prefix.strip_prefix('/') {
                ("/".to_string(), stripped)
            } else {
                ("".to_string(), after_prefix)
            }
        } else if b.len() >= 2 && b[0] == b'/' && b[1] == b'/' {
            parse_unc_anchor(&normalized[2..])
        } else if is_windows_drive_prefix(&normalized) {
            let drive = (b[0] as char).to_ascii_lowercase();
            let rest = &normalized[2..];
            if rest.starts_with('/') {
                (format!("drive:{drive}:"), rest)
            } else {
                (format!("drive_rel:{drive}:"), rest)
            }
        } else if let Some(stripped) = normalized.strip_prefix('/') {
            ("/".to_string(), stripped)
        } else {
            ("".to_string(), normalized.as_str())
        }
    } else if let Some(stripped) = normalized.strip_prefix('/') {
        ("/".to_string(), stripped)
    } else {
        ("".to_string(), normalized.as_str())
    };

    let mut parts: Vec<String> = Vec::new();
    for seg in tail.split('/') {
        if seg.is_empty() || seg == "." {
            continue;
        }
        if seg == ".." {
            if anchor.is_empty() {
                if parts.last().is_some_and(|p| p != "..") {
                    parts.pop();
                } else {
                    parts.push("..".to_string());
                }
            } else {
                parts.pop();
            }
            continue;
        }
        if is_windows {
            parts.push(py_lower(seg));
        } else {
            parts.push(seg.to_string());
        }
    }
    (anchor, parts)
}

pub fn check_containment(
    base_dir: &str,
    target_path: &str,
    is_windows: bool,
) -> Result<(), String> {
    let (base_anchor, base_parts) = normalize_path(base_dir, is_windows);
    let (target_anchor, target_parts) = normalize_path(target_path, is_windows);
    if base_anchor != target_anchor
        || target_parts.len() < base_parts.len()
        || target_parts[..base_parts.len()] != base_parts[..]
    {
        return Err("Path resolves outside base directory.".to_string());
    }
    Ok(())
}

pub fn safe_join_prepare(
    base_dir: &str,
    target_path: Option<&str>,
    is_windows: bool,
) -> Result<String, String> {
    let cleaned_rel = sanitize_relative_path(target_path)?;
    let joined = if cleaned_rel.is_empty() {
        base_dir.to_string()
    } else {
        format!("{base_dir}/{cleaned_rel}")
    };
    check_containment(base_dir, &joined, is_windows)?;
    Ok(cleaned_rel)
}

pub fn validate_zip_entries(
    entries: &[ZipEntry<'_>],
    max_uncompressed_bytes: i64,
    max_files: i64,
    max_ratio: f64,
) -> Result<Vec<String>, String> {
    if max_files < 0 || (entries.len() as i64) > max_files {
        return Err(format!("ZIP contains too many files (max {max_files})."));
    }
    let mut total_uncompressed: u128 = 0;
    let mut total_compressed: u128 = 0;
    let mut safe_entries = Vec::with_capacity(entries.len());

    for entry in entries {
        if ((entry.external_attr >> 16) & 0o170000) == 0o120000 {
            return Err("Symbolic links in ZIP archives are forbidden.".to_string());
        }
        let cleaned_entry = sanitize_relative_path(Some(entry.filename))?;
        safe_entries.push(cleaned_entry);

        total_uncompressed = total_uncompressed.saturating_add(entry.file_size as u128);
        total_compressed = total_compressed.saturating_add(entry.compress_size as u128);

        if max_uncompressed_bytes < 0 || total_uncompressed > (max_uncompressed_bytes as u128) {
            return Err("ZIP uncompressed payload size limit exceeded.".to_string());
        }
    }

    if total_compressed > 0 {
        let ratio = (total_uncompressed as f64) / (total_compressed as f64);
        if ratio > max_ratio && total_uncompressed > 1_000_000 {
            return Err("Zip bomb detected (excessive compression ratio).".to_string());
        }
    } else if total_uncompressed > 1_000_000 {
        return Err("Zip bomb detected (zero compressed size for non-empty payload).".to_string());
    }

    Ok(safe_entries)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extended_windows_prefix_accepts_unicode_at_the_probe_boundary() {
        let (_, parts) = normalize_path("//?/aéé/file", true);
        assert_eq!(parts, ["aéé", "file"]);
    }

    #[test]
    fn rejects_reserved_windows_names_with_spaces_or_dots() {
        assert!(sanitize_relative_path(Some("CON /file")).is_err());
        assert!(sanitize_relative_path(Some("folder/NUL.")).is_err());
        assert_eq!(
            sanitize_relative_path(Some("folder/console.txt")).unwrap(),
            "folder/console.txt"
        );
    }
}

#[test]
fn windows_path_normalization_uses_python_casing() {
    assert_eq!(
        normalize_path("//\u{16ea0}Σ/\u{0295}Σ/\u{16ebb}Σ", true),
        (
            "unc:\u{16ea0}σ/\u{0295}ς".to_owned(),
            vec!["\u{16ebb}σ".to_owned()],
        )
    );
}
