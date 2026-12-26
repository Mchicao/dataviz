use std::fs;
use std::path::{Path, PathBuf};

use dataviz_pycompat::strip;
use dataviz_service_core::{ServiceError, ServiceResult};
use serde_json::{Value, json};

use crate::paths::{path_name, suffix};

const PBIP_SUFFIX: &str = ".pbip";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EntryKind {
    Missing,
    File,
    Directory,
}

fn entry_kind(path: &Path) -> ServiceResult<EntryKind> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(EntryKind::Missing);
        }
        Err(error) => return Err(ServiceError::internal(error)),
    };
    let kind = metadata.file_type();
    if kind.is_symlink() {
        return Err(ServiceError::internal(
            "Symlinked or junctioned Power BI artifact is not allowed",
        ));
    }
    if kind.is_file() {
        Ok(EntryKind::File)
    } else if kind.is_dir() {
        Ok(EntryKind::Directory)
    } else {
        Err(ServiceError::internal(
            "Non-regular Power BI artifact is not allowed",
        ))
    }
}

fn contained_kind(root: &Path, path: &Path) -> ServiceResult<EntryKind> {
    let relative = path
        .strip_prefix(root)
        .map_err(|_| ServiceError::internal("Power BI artifact escapes project root"))?;
    let mut current = root.to_owned();
    let mut kind = entry_kind(&current)?;
    for part in relative.components() {
        current.push(part);
        kind = entry_kind(&current)?;
        if kind == EntryKind::Missing {
            break;
        }
    }
    Ok(kind)
}

fn is_file(root: &Path, path: &Path) -> ServiceResult<bool> {
    Ok(contained_kind(root, path)? == EntryKind::File)
}

fn is_directory(root: &Path, path: &Path) -> ServiceResult<bool> {
    Ok(contained_kind(root, path)? == EntryKind::Directory)
}

fn sorted_entries(root: &Path) -> ServiceResult<Vec<(PathBuf, EntryKind)>> {
    let mut entries = Vec::new();
    for entry in fs::read_dir(root).map_err(ServiceError::internal)? {
        let path = entry.map_err(ServiceError::internal)?.path();
        let kind = entry_kind(&path)?;
        entries.push((path, kind));
    }
    entries.sort_by_key(|(path, _)| path_name(path));
    Ok(entries)
}

fn read_json(path: &Path) -> ServiceResult<Value> {
    let raw = fs::read(path).map_err(ServiceError::internal)?;
    let raw = raw.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&raw);
    let text = std::str::from_utf8(raw).map_err(ServiceError::internal)?;
    let text = strip(text);
    if text.is_empty() {
        return Ok(json!({}));
    }
    serde_json::from_str(text).map_err(|_| ServiceError::internal("Invalid JSON in PBIP project"))
}

pub fn looks_like_pbixproj(root: &Path) -> ServiceResult<bool> {
    Ok(is_file(root, &root.join(".pbixproj.json"))?
        || (is_directory(root, &root.join("Model"))? && is_directory(root, &root.join("Report"))?))
}

pub fn pbip_model_cache(project: &Path) -> ServiceResult<Option<PathBuf>> {
    if entry_kind(project)? != EntryKind::Directory || looks_like_pbixproj(project)? {
        return Ok(None);
    }
    let Some(semantic_model) = locate_semantic_model(project)? else {
        return Ok(None);
    };
    let cache = semantic_model.join(".pbi").join("cache.abf");
    Ok(is_file(project, &cache)?.then_some(cache))
}

fn resolve_pbip_entry(root: &Path) -> ServiceResult<PathBuf> {
    let mut entries = sorted_entries(root)?
        .into_iter()
        .filter(|(path, kind)| *kind == EntryKind::File && suffix(&path_name(path)) == PBIP_SUFFIX)
        .map(|(path, _)| path);
    match (entries.next(), entries.next()) {
        (Some(entry), None) => Ok(entry),
        (Some(_), Some(_)) => Err(ServiceError::internal(
            "Ambiguous PBIP project: multiple .pbip entry files found",
        )),
        _ => Err(ServiceError::internal(
            "Directory is not a PBIP project: no .pbip entry file found",
        )),
    }
}

fn resolve_contained_part(root: &Path, base: &Path, reference: &str) -> ServiceResult<PathBuf> {
    let escapes = || ServiceError::internal("PBIP reference escapes project root");
    let unresolved = || ServiceError::internal("Unresolved PBIP reference");
    let reference = strip(reference).replace('\\', "/");
    if reference.is_empty() {
        return Err(unresolved());
    }
    if reference.starts_with('/') || reference.chars().nth(1) == Some(':') {
        return Err(escapes());
    }
    let mut current = base.to_owned();
    for segment in reference.split('/') {
        match segment {
            "" | "." => {}
            ".." => {
                if current == root || !current.pop() {
                    return Err(escapes());
                }
            }
            segment if segment.contains(':') => return Err(escapes()),
            segment => {
                current.push(segment);
                entry_kind(&current)?;
            }
        }
    }
    if current == root || !current.starts_with(root) {
        return Err(escapes());
    }
    if is_directory(root, &current)? {
        Ok(current)
    } else {
        Err(unresolved())
    }
}

fn only_sibling(
    entries: &[(PathBuf, EntryKind)],
    extension: &str,
    ambiguous: &'static str,
) -> ServiceResult<Option<PathBuf>> {
    let mut siblings = entries.iter().filter(|(path, kind)| {
        *kind == EntryKind::Directory && path_name(path).to_lowercase().ends_with(extension)
    });
    match (siblings.next(), siblings.next()) {
        (_, Some(_)) => Err(ServiceError::internal(ambiguous)),
        (found, None) => Ok(found.map(|(path, _)| path.clone())),
    }
}

fn manifest_report(root: &Path, manifest: &Value) -> ServiceResult<Option<PathBuf>> {
    let Some(artifacts) = manifest.get("artifacts") else {
        return Ok(None);
    };
    let artifacts = artifacts
        .as_array()
        .ok_or_else(|| ServiceError::internal("Invalid PBIP manifest: artifacts must be a list"))?;
    let mut references = Vec::new();
    for path in artifacts
        .iter()
        .filter_map(|artifact| artifact.get("report"))
        .filter_map(|report| report.get("path"))
    {
        references.push(path.as_str().ok_or_else(|| {
            ServiceError::internal("Invalid PBIP manifest: report.path must be a string")
        })?);
    }
    match references.as_slice() {
        [] => Ok(None),
        [reference] => resolve_contained_part(root, root, reference).map(Some),
        _ => Err(ServiceError::internal(
            "Ambiguous PBIP manifest: multiple report references declared",
        )),
    }
}

pub(crate) fn locate_report(root: &Path) -> ServiceResult<Option<PathBuf>> {
    let manifest = read_json(&resolve_pbip_entry(root)?)?;
    match manifest_report(root, &manifest)? {
        Some(report) => Ok(Some(report)),
        None => only_sibling(
            &sorted_entries(root)?,
            ".report",
            "Ambiguous PBIP project: multiple .Report directories found",
        ),
    }
}

fn locate_semantic_model(root: &Path) -> ServiceResult<Option<PathBuf>> {
    if let Some(report) = locate_report(root)? {
        let definition = report.join("definition.pbir");
        if is_file(root, &definition)?
            && let Some(path) = read_json(&definition)?.pointer("/datasetReference/byPath/path")
        {
            let path = path.as_str().ok_or_else(|| {
                ServiceError::internal(
                    "Invalid definition.pbir: datasetReference.byPath.path must be a string",
                )
            })?;
            return resolve_contained_part(root, &report, path).map(Some);
        }
    }
    only_sibling(
        &sorted_entries(root)?,
        ".semanticmodel",
        "Ambiguous PBIP project: multiple .SemanticModel directories found",
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(root: &Path, relative: &str, content: &str) {
        let path = root.join(relative);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }

    fn project(reference: &str) -> tempfile::TempDir {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        write(
            root,
            "Sales.pbip",
            r#"{"artifacts": [{"report": {"path": "Sales.Report"}}]}"#,
        );
        write(
            root,
            "Sales.Report/definition.pbir",
            &json!({"datasetReference": {"byPath": {"path": reference}}}).to_string(),
        );
        write(root, "Sales.SemanticModel/.pbi/cache.abf", "model-cache");
        directory
    }

    #[test]
    fn project_offers_the_model_cache_its_report_references() {
        let directory = project("../Sales.SemanticModel");
        let cache = pbip_model_cache(directory.path()).unwrap().unwrap();
        assert_eq!(fs::read(cache).unwrap(), b"model-cache");
    }

    #[test]
    fn model_references_cannot_leave_the_project() {
        for reference in [
            "../../outside",
            "/outside",
            "C:/outside",
            "..",
            "../Missing",
        ] {
            assert!(pbip_model_cache(project(reference).path()).is_err());
        }
    }

    #[test]
    fn extracted_projects_have_no_model_cache() {
        let directory = tempfile::tempdir().unwrap();
        fs::create_dir(directory.path().join("Model")).unwrap();
        fs::create_dir(directory.path().join("Report")).unwrap();
        assert_eq!(pbip_model_cache(directory.path()).unwrap(), None);
    }
}
