use std::fs::{self, File};
use std::io::Read;
use std::path::{Component, Path, PathBuf};

use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use zip::ZipArchive;

use crate::cli::{Failure, Outcome};

const UTF8_BOM: [u8; 3] = [0xEF, 0xBB, 0xBF];
const DEFAULT_MAX_TWBX_RATIO: f64 = 100.0;

pub fn is_symlink_or_junction(path: &Path) -> bool {
    let Ok(metadata) = fs::symlink_metadata(path) else {
        return false;
    };
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        metadata.file_type().is_symlink() || metadata.file_attributes() & 0x400 != 0
    }
    #[cfg(not(windows))]
    {
        metadata.file_type().is_symlink()
    }
}

pub fn check_path_budget(value: &str, max_bytes: usize, label: &str) -> Outcome<()> {
    if value.contains('\0') {
        return Err(Failure::new(format!("{label} path contains null byte.")));
    }
    if value.len() > max_bytes {
        return Err(Failure::new(format!("{label} path budget exceeded.")));
    }
    Ok(())
}

pub fn check_no_symlink_chain(path: &Path, anchor: &Path, label: &str) -> Outcome<()> {
    if is_symlink_or_junction(anchor) {
        return Err(Failure::new(format!(
            "{label} must not traverse symlinks or junctions."
        )));
    }
    let rel = path
        .strip_prefix(anchor)
        .map_err(|_| Failure::new(format!("{label} path escapes anchor directory.")))?;
    let mut current = anchor.to_path_buf();
    for component in rel.components() {
        current.push(component.as_os_str());
        if is_symlink_or_junction(&current) {
            return Err(Failure::new(format!(
                "{label} must not traverse symlinks or junctions."
            )));
        }
    }
    Ok(())
}

pub fn check_no_linked_ancestors(path: &Path, label: &str) -> Outcome<()> {
    for ancestor in path.ancestors() {
        if is_symlink_or_junction(ancestor) {
            return Err(Failure::new(format!(
                "{label} input path must not traverse links."
            )));
        }
    }
    Ok(())
}

pub fn lexical_absolute(path: &Path) -> Outcome<PathBuf> {
    if path.is_absolute() {
        Ok(normalize_lexical(path))
    } else {
        let cwd = std::env::current_dir().map_err(Failure::from)?;
        Ok(normalize_lexical(&cwd.join(path)))
    }
}

pub fn normalize_lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

pub fn lexical_within_root(root: &Path, raw_rel: &str) -> Option<PathBuf> {
    let rel = Path::new(raw_rel);
    if rel.is_absolute() {
        return None;
    }
    let mut parts = Vec::new();
    for component in rel.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                parts.pop()?;
            }
            Component::Normal(part) => parts.push(part),
            Component::RootDir | Component::Prefix(_) => return None,
        }
    }
    let mut current = root.to_path_buf();
    for part in parts {
        current.push(part);
    }
    Some(current)
}

pub fn list_dir_bounded(
    dir: &Path,
    max_items: usize,
    max_path_bytes: usize,
    label: &str,
) -> Outcome<Vec<String>> {
    let mut entries = Vec::new();
    for item in fs::read_dir(dir).map_err(|error| Failure::io(dir, &error))? {
        let entry = item.map_err(|error| Failure::io(dir, &error))?;
        let name = entry
            .file_name()
            .into_string()
            .map_err(|_| Failure::new(format!("{label} directory entry must be valid UTF-8.")))?;
        check_path_budget(&name, max_path_bytes, label)?;
        if entries.len() >= max_items {
            return Err(Failure::new(format!(
                "{label} directory entry budget exceeded."
            )));
        }
        entries.push(name);
    }
    Ok(entries)
}

pub fn semantic_data_directory(migration_root: &Path) -> Outcome<PathBuf> {
    let mut candidates = Vec::new();
    for entry in
        fs::read_dir(migration_root).map_err(|error| Failure::io(migration_root, &error))?
    {
        let entry = entry.map_err(|error| Failure::io(migration_root, &error))?;
        let path = entry.path();
        let name = path
            .file_name()
            .and_then(|value| value.to_str())
            .unwrap_or_default();
        if name.ends_with(".SemanticModel") && path.is_dir() {
            let data = path.join("Data");
            if data.is_dir() {
                candidates.push(data);
            }
        }
    }
    candidates.sort();
    if candidates.len() != 1 {
        return Err(Failure::raised(
            "ValueError",
            format!(
                "Se esperaba exactamente una carpeta *.SemanticModel/Data; se encontraron {}",
                candidates.len()
            ),
        ));
    }
    Ok(candidates.remove(0))
}

pub fn read_bounded_bytes(path: &Path, max_bytes: usize, label: &str) -> Outcome<Vec<u8>> {
    let metadata = fs::symlink_metadata(path).map_err(|error| Failure::io(path, &error))?;
    if is_symlink_or_junction(path) || !metadata.is_file() {
        return Err(Failure::new(format!(
            "{label} requires regular non-symlink files: {}",
            path.display()
        )));
    }
    if metadata.len() > max_bytes as u64 {
        return Err(Failure::new(format!(
            "{label} file exceeds byte budget: {}",
            path.display()
        )));
    }
    let file = File::open(path).map_err(|error| Failure::io(path, &error))?;
    let mut raw = Vec::new();
    file.take((max_bytes as u64).saturating_add(1))
        .read_to_end(&mut raw)
        .map_err(|error| Failure::io(path, &error))?;
    if raw.len() > max_bytes {
        return Err(Failure::new(format!(
            "{label} file exceeds byte budget: {}",
            path.display()
        )));
    }
    Ok(raw)
}

pub struct ReadLimits<'a> {
    pub max_total_bytes: usize,
    pub max_files: usize,
    pub max_file_bytes: usize,
    pub max_path_bytes: usize,
    pub catch_os_error: bool,
    pub catch_decode_error: bool,
    pub label: &'a str,
}

pub fn read_bounded_text(
    path: &Path,
    anchor: &Path,
    resolved_root: &Path,
    total_bytes: &mut usize,
    total_files: &mut usize,
    limits: &ReadLimits<'_>,
) -> Outcome<(bool, String)> {
    let label = limits.label;
    let path_str = path.to_string_lossy();
    check_path_budget(&path_str, limits.max_path_bytes, label)?;
    check_no_symlink_chain(path, anchor, label)?;
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(_) if limits.catch_os_error => return Ok((false, String::new())),
        Err(error) => return Err(Failure::io(path, &error)),
    };
    if is_symlink_or_junction(path) {
        return Err(Failure::new(format!(
            "{label} must not read symlink or junction files."
        )));
    }
    if !metadata.is_file() {
        if limits.catch_os_error {
            return Ok((false, String::new()));
        }
        return Err(Failure::new(format!("{label} requires regular files.")));
    }
    let resolved = match fs::canonicalize(path) {
        Ok(resolved) => resolved,
        Err(_) if limits.catch_os_error => return Ok((false, String::new())),
        Err(error) => return Err(Failure::io(path, &error)),
    };
    if !resolved.starts_with(resolved_root) {
        return Err(Failure::new(format!(
            "{label} file escapes root directory."
        )));
    }
    *total_files = total_files.saturating_add(1);
    if *total_files > limits.max_files {
        return Err(Failure::new(format!("{label} file count budget exceeded.")));
    }
    if metadata.len() > limits.max_file_bytes as u64 {
        return Err(Failure::new(format!("{label} file exceeds byte budget.")));
    }
    let file = match File::open(path) {
        Ok(file) => file,
        Err(_) if limits.catch_os_error => return Ok((false, String::new())),
        Err(error) => return Err(Failure::io(path, &error)),
    };
    let mut raw = Vec::new();
    if let Err(error) = file
        .take((limits.max_file_bytes as u64).saturating_add(1))
        .read_to_end(&mut raw)
    {
        if limits.catch_os_error {
            return Ok((false, String::new()));
        }
        return Err(Failure::io(path, &error));
    }
    if raw.len() > limits.max_file_bytes {
        return Err(Failure::new(format!("{label} file exceeds byte budget.")));
    }
    *total_bytes = total_bytes.saturating_add(raw.len());
    if *total_bytes > limits.max_total_bytes {
        return Err(Failure::new(format!("{label} total file budget exceeded.")));
    }
    let decoded = match String::from_utf8(raw) {
        Ok(text) => text,
        Err(_) if limits.catch_decode_error => return Ok((false, String::new())),
        Err(_) => {
            return Err(Failure::new(format!("{label} file must be valid UTF-8.")));
        }
    };
    Ok((true, normalize_newlines(&decoded)))
}

pub fn normalize_newlines(text: &str) -> String {
    text.replace("\r\n", "\n").replace('\r', "\n")
}

pub fn decode_utf8_strip_bom(raw: &[u8], label: &str) -> Outcome<String> {
    let body = raw.strip_prefix(&UTF8_BOM).unwrap_or(raw);
    std::str::from_utf8(body)
        .map(normalize_newlines)
        .map_err(|_| Failure::new(format!("{label} must be valid UTF-8.")))
}

pub fn sha256_lower_hex(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

pub fn sha256_upper_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for byte in digest {
        out.push_str(&format!("{byte:02X}"));
    }
    out
}

pub fn write_text_file(path: &Path, content: &str) -> Outcome<()> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent).map_err(|error| Failure::io(parent, &error))?;
    }
    fs::write(path, content).map_err(|error| Failure::io(path, &error))
}

pub fn read_twb_xml(
    path: &Path,
    max_xml_bytes: usize,
    max_source_bytes: usize,
) -> Outcome<(String, String)> {
    if is_symlink_or_junction(path) {
        return Err(Failure::new(
            "Tableau source must not be a symlink or junction.",
        ));
    }
    let resolved = fs::canonicalize(path).map_err(|error| Failure::io(path, &error))?;
    let metadata =
        fs::symlink_metadata(&resolved).map_err(|error| Failure::io(&resolved, &error))?;
    if !metadata.is_file() {
        return Err(Failure::new(format!(
            "Tableau source must be a regular file: {}",
            resolved.display()
        )));
    }
    if metadata.len() > max_source_bytes as u64 {
        return Err(Failure::new("Tableau source file exceeds byte budget."));
    }
    let ext = resolved
        .extension()
        .and_then(|value| value.to_str())
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();
    match ext.as_str() {
        "twb" => {
            let raw = read_bounded_bytes(&resolved, max_xml_bytes, "TWB source")?;
            let hash = sha256_upper_hex(&raw);
            let xml = decode_utf8_strip_bom(&raw, "TWB source")?;
            Ok((xml, hash))
        }
        "twbx" => {
            let raw = read_bounded_bytes(&resolved, max_source_bytes, "TWBX source")?;
            let hash = sha256_upper_hex(&raw);
            let cursor = std::io::Cursor::new(&raw);
            let mut archive = ZipArchive::new(cursor)
                .map_err(|error| Failure::new(format!("Invalid TWBX archive: {error}")))?;
            let mut entries = Vec::with_capacity(archive.len());
            for index in 0..archive.len() {
                let entry = archive
                    .by_index_raw(index)
                    .map_err(|error| Failure::new(format!("Invalid TWBX entry: {error}")))?;
                let filename = entry
                    .name()
                    .map_err(|error| Failure::new(format!("Invalid TWBX member name: {error}")))?
                    .into_owned();
                entries.push(json!({
                    "filename": filename,
                    "external_attr": u64::from(entry.external_attributes()),
                    "file_size": entry.size(),
                    "compress_size": entry.compressed_size(),
                    "is_dir": entry.is_dir(),
                }));
            }
            let request = serde_json::to_vec(&json!({
                "protocol": dataviz_twbx_extractor::PROTOCOL,
                "op": "plan_selective_twb",
                "output_dir": "in-memory",
                "is_windows": cfg!(windows),
                "archive_size": raw.len() as u64,
                "max_archive_bytes": dataviz_twbx_extractor::DEFAULT_MAX_ARCHIVE_BYTES as i64,
                "max_members": dataviz_twbx_extractor::DEFAULT_MAX_MEMBERS as i64,
                "max_twb_bytes": max_xml_bytes.min(dataviz_twbx_extractor::DEFAULT_MAX_TWB_BYTES as usize) as i64,
                "max_file_bytes": dataviz_twbx_extractor::DEFAULT_MAX_FILE_BYTES,
                "max_total_bytes": dataviz_twbx_extractor::DEFAULT_MAX_SELECTIVE_TOTAL_BYTES,
                "max_ratio": DEFAULT_MAX_TWBX_RATIO,
                "max_ratio_text": "100.0",
                "entries": entries,
            }))
            .map_err(|error| Failure::new(format!("Failed to encode TWBX request: {error}")))?;
            let response: Value = serde_json::from_slice(&dataviz_twbx_extractor::run(&request))
                .map_err(|error| Failure::new(format!("Invalid TWBX planner response: {error}")))?;
            if response.get("status").and_then(Value::as_str) != Some("ok") {
                let message = response
                    .get("message")
                    .or_else(|| response.get("reason"))
                    .and_then(Value::as_str)
                    .unwrap_or("TWBX extraction rejected");
                return Err(Failure::new(message));
            }
            let twb_index = response
                .get("twb_index")
                .and_then(Value::as_u64)
                .and_then(|value| usize::try_from(value).ok())
                .ok_or_else(|| Failure::new("TWBX planner response missing twb_index"))?;
            let twb_entry = archive
                .by_index(twb_index)
                .map_err(|error| Failure::new(format!("Failed to open TWB entry: {error}")))?;
            if twb_entry.encrypted() {
                return Err(Failure::new("Encrypted TWB entry is not supported."));
            }
            let mut twb_bytes = Vec::new();
            twb_entry
                .take((max_xml_bytes as u64).saturating_add(1))
                .read_to_end(&mut twb_bytes)
                .map_err(|error| Failure::new(format!("Failed to read TWB entry: {error}")))?;
            if twb_bytes.len() > max_xml_bytes {
                return Err(Failure::new("Extracted TWB exceeds XML byte budget."));
            }
            let xml = decode_utf8_strip_bom(&twb_bytes, "Extracted TWB")?;
            Ok((xml, hash))
        }
        other => Err(Failure::new(format!(
            "Unsupported Tableau source suffix: .{other}"
        ))),
    }
}

pub fn json_pretty(value: &Value) -> Outcome<String> {
    serde_json::to_string_pretty(value)
        .map_err(|error| Failure::new(format!("Failed to serialize JSON: {error}")))
}
