use std::path::{Component, Path, PathBuf};

pub fn file_name(name: &str) -> &str {
    name.trim_end_matches('/').rsplit('/').next().unwrap_or("")
}

pub fn suffix(name: &str) -> String {
    let name = file_name(name);
    match name.rfind('.') {
        Some(index) if index > 0 && index + 1 < name.len() => name[index..].to_lowercase(),
        _ => String::new(),
    }
}

pub fn stem(name: &str) -> &str {
    let name = file_name(name);
    match name.rfind('.') {
        Some(index) if index > 0 && index + 1 < name.len() => &name[..index],
        _ => name,
    }
}

pub fn path_name(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default()
}

pub fn safe_archive_path(name: &str) -> Option<PathBuf> {
    let normalized = name.replace('\\', "/");
    if normalized.starts_with('/') {
        return None;
    }
    let mut relative = PathBuf::new();
    for part in normalized
        .split('/')
        .filter(|part| !part.is_empty() && *part != ".")
    {
        let mut components = Path::new(part).components();
        match (components.next(), components.next()) {
            (Some(Component::Normal(_)), None) if !part.contains('\0') => relative.push(part),
            _ => return None,
        }
    }
    Some(relative)
}

pub fn posix_relative(path: &Path, root: &Path) -> Option<String> {
    let relative = path.strip_prefix(root).ok()?;
    let parts: Vec<_> = relative
        .components()
        .map(|part| part.as_os_str().to_string_lossy().into_owned())
        .collect();
    Some(parts.join("/"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn source_names_follow_python_path_rules() {
        assert_eq!(suffix("Report.TWBX"), ".twbx");
        assert_eq!(suffix("folder.zip/report"), "");
        assert_eq!(suffix(".pbix"), "");
        assert_eq!(suffix("report."), "");
        assert_eq!(stem("Sales.v2.pbix"), "Sales.v2");
        assert_eq!(stem("a/b/report.twb"), "report");
    }

    #[test]
    fn archive_paths_never_leave_the_destination() {
        assert_eq!(
            safe_archive_path("a//./b\\c.json"),
            Some(["a", "b", "c.json"].iter().collect())
        );
        for unsafe_name in [
            "/etc/passwd",
            "\\\\host\\share",
            "../x",
            "a/../../x",
            "a\\..\\x",
        ] {
            assert_eq!(safe_archive_path(unsafe_name), None);
        }
    }
}
