use std::fs;
use std::path::{Path, PathBuf};

use dataviz_pycompat::strip;
use dataviz_service_core::{ServiceError, ServiceResult};
use serde_json::{Value, json};

use crate::analyzers::sanitize_artifact_path;
use crate::archive::ArchiveLimits;
use crate::calculation_items::{CalculationGroup, CalculationItems};
use crate::dataset::file_identity;
use crate::errors::migration_input_error;
use crate::paths::{path_name, suffix};
use crate::pbit::{decode_member, object, schema_node};
use crate::ports::{PbixImporter, PowerBiProjectReader};
use crate::source_ast::{POWER_BI, Provenance, SourceAst, SourceNode, stable_node_id};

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
    serde_json::from_str(text)
        .map_err(|_| project_error("A file of the project is not valid JSON."))
}

pub fn looks_like_pbixproj(root: &Path) -> ServiceResult<bool> {
    Ok(is_file(root, &root.join(".pbixproj.json"))?
        || (is_directory(root, &root.join("Model"))? && is_directory(root, &root.join("Report"))?))
}

pub fn pbip_model_cache(project: &Path) -> ServiceResult<Option<PathBuf>> {
    if entry_kind(project)? != EntryKind::Directory || looks_like_pbixproj(project)? {
        return Ok(None);
    }
    let report = locate_report(project)?;
    let Some(semantic_model) = locate_semantic_model(project, report.as_deref())? else {
        return Ok(None);
    };
    let cache = semantic_model.join(".pbi").join("cache.abf");
    Ok(is_file(project, &cache)?.then_some(cache))
}

pub fn import_pbip(
    projects: &dyn PowerBiProjectReader,
    pbix: &dyn PbixImporter,
    source: &Path,
    project: &Path,
    workspace_root: &Path,
    limits: ArchiveLimits,
) -> ServiceResult<SourceAst> {
    if looks_like_pbixproj(project)? {
        return Err(project_error(
            "This is a pbi-tools project. Save the report from Power BI Desktop as .pbip or .pbix and import that file.",
        ));
    }
    let name = path_name(project);
    let mut children = Vec::new();
    let mut metadata = object(json!({"source_name": name}));
    let report = project_report(project, source)?;
    if let Some(folder) = locate_semantic_model(project, report.as_deref())? {
        let (model, groups) = semantic_model(projects, project, &folder, &name)?;
        if !groups.is_empty() {
            metadata.insert("calculation_groups".into(), groups.into());
        }
        children.push(model);
    }
    if let Some(folder) = report {
        let found = pbix
            .read_project_report(&folder, limits, children.first())?
            .ok_or_else(|| project_error("The report folder of the project has no report."))?;
        if !found.visual_calculations.is_empty() {
            metadata.insert(
                "visual_calculations".into(),
                found.visual_calculations.into(),
            );
        }
        children.push(found.report);
    }
    if children.is_empty() {
        return Err(project_error(
            "The project has no report or semantic model folder.",
        ));
    }
    let artifact_path = sanitize_artifact_path(source, workspace_root)
        .map_err(|_| ServiceError::internal("artifact path could not be sanitized"))?;
    let (artifact_hash, _) = file_identity(source)?;
    let mut root = SourceNode::power_bi(
        stable_node_id(POWER_BI, &["pbip", &name]).map_err(ServiceError::internal)?,
        "document",
        "pbip",
        name,
    );
    root.attributes = object(json!({"format": "pbip"}));
    root.children = children;
    let document = SourceAst {
        origin_kind: POWER_BI.into(),
        root,
        provenance: Some(Provenance::new(artifact_path, artifact_hash, POWER_BI)),
        metadata,
    };
    document.validate().map_err(ServiceError::internal)?;
    Ok(document)
}

fn semantic_model(
    projects: &dyn PowerBiProjectReader,
    root: &Path,
    folder: &Path,
    name: &str,
) -> ServiceResult<(SourceNode, Vec<String>)> {
    if is_directory(root, &folder.join("definition"))? {
        let mut model = projects.read_semantic_model(folder)?;
        let groups = take_tmdl_groups(&mut model)?;
        return Ok((model, groups));
    }
    let schema = folder.join("model.bim");
    if !is_file(root, &schema)? {
        return Err(project_error(format!(
            "The semantic model folder \"{}\" has no model definition.",
            path_name(folder)
        )));
    }
    let raw = fs::read(&schema).map_err(ServiceError::internal)?;
    decode_member(&raw, "model.bim")
        .and_then(|(text, _)| schema_node(&text, name))
        .map_err(|error| project_error(format!("The semantic model could not be read: {error}")))
}

#[derive(serde::Deserialize)]
struct TmdlGroup {
    columns: Vec<(String, Option<String>)>,
    items: Vec<(String, String)>,
    selections: Vec<String>,
}

fn take_tmdl_groups(model: &mut SourceNode) -> ServiceResult<Vec<String>> {
    let mut groups = Vec::new();
    let mut names = Vec::new();
    for table in model
        .children
        .iter_mut()
        .filter(|node| node.origin_tag == "table")
    {
        let Some(group) = table
            .children
            .iter_mut()
            .find(|node| node.origin_tag == "calculation_group")
        else {
            continue;
        };
        let group: TmdlGroup =
            serde_json::from_value(Value::Object(std::mem::take(&mut group.attributes)))
                .map_err(ServiceError::internal)?;
        names.push(table.name.clone());
        groups.push(CalculationGroup {
            table: table.name.clone(),
            columns: group.columns,
            items: group.items,
            selections: group.selections,
        });
    }
    if groups.is_empty() {
        return Ok(names);
    }
    model.children.retain_mut(|table| {
        if table.origin_tag != "table"
            || !table
                .children
                .iter()
                .any(|node| node.origin_tag == "calculation_group")
        {
            return true;
        }
        table.children.retain(|node| node.origin_tag == "measure");
        !table.children.is_empty()
    });
    let measures: Vec<_> = model
        .children
        .iter_mut()
        .filter(|node| node.origin_tag == "table")
        .flat_map(|table| &mut table.children)
        .filter(|node| node.origin_tag == "measure")
        .collect();
    let measure_names: Vec<_> = measures.iter().map(|node| node.name.clone()).collect();
    let items = CalculationItems::new(groups, &measure_names);
    for measure in measures {
        if let Some(expression) = measure
            .attributes
            .get("expression")
            .and_then(Value::as_str)
            .and_then(|text| items.inlined(text))
        {
            measure
                .attributes
                .insert("expression".into(), expression.into());
        }
    }
    Ok(names)
}

fn project_error(message: impl Into<String>) -> ServiceError {
    migration_input_error("PROJECT", message)
}

fn resolve_pbip_entry(root: &Path) -> ServiceResult<Option<PathBuf>> {
    let mut entries = sorted_entries(root)?
        .into_iter()
        .filter(|(path, kind)| *kind == EntryKind::File && suffix(&path_name(path)) == PBIP_SUFFIX)
        .map(|(path, _)| path);
    match (entries.next(), entries.next()) {
        (Some(_), Some(_)) => Err(project_error(
            "The project folder has several .pbip files. Upload one project at a time.",
        )),
        (entry, _) => Ok(entry),
    }
}

fn resolve_contained_part(root: &Path, base: &Path, reference: &str) -> ServiceResult<PathBuf> {
    let reference = strip(reference).replace('\\', "/");
    let escapes = || project_error("The project refers to a folder outside of it.");
    let unresolved = || {
        project_error(format!(
            "The project needs the folder \"{}\", which is not in the file.",
            path_name(Path::new(&reference))
        ))
    };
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
    extensions: &[&str],
    ambiguous: &'static str,
) -> ServiceResult<Option<PathBuf>> {
    let mut siblings = entries.iter().filter(|(path, kind)| {
        let name = path_name(path).to_lowercase();
        *kind == EntryKind::Directory && extensions.iter().any(|end| name.ends_with(end))
    });
    match (siblings.next(), siblings.next()) {
        (_, Some(_)) => Err(project_error(ambiguous)),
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
        [reference]
            if reference.to_ascii_lowercase().ends_with(".report")
                && !reference.contains(['/', '\\', ':'])
                && entry_kind(&root.join(reference))? == EntryKind::Missing
                && resolve_pbip_entry(root)?.is_some() =>
        {
            if let Some(folder) = sibling_report(root)? {
                return Ok(Some(folder));
            }
            resolve_contained_part(root, root, reference).map(Some)
        }
        [reference] => resolve_contained_part(root, root, reference).map(Some),
        _ => Err(ServiceError::internal(
            "Ambiguous PBIP manifest: multiple report references declared",
        )),
    }
}

fn project_report(root: &Path, source: &Path) -> ServiceResult<Option<PathBuf>> {
    if source.parent() == Some(root)
        && suffix(&path_name(source)) == PBIP_SUFFIX
        && is_file(root, source)?
    {
        return match manifest_report(root, &read_json(source)?)? {
            Some(folder) => Ok(Some(folder)),
            None => locate_report(root),
        };
    }
    locate_report(root)
}

fn sibling_report(root: &Path) -> ServiceResult<Option<PathBuf>> {
    only_sibling(
        &sorted_entries(root)?,
        &[".report"],
        "The project folder has several reports. Upload one report at a time.",
    )
}

pub(crate) fn locate_report(root: &Path) -> ServiceResult<Option<PathBuf>> {
    if let Some(entry) = resolve_pbip_entry(root)?
        && let Some(folder) = manifest_report(root, &read_json(&entry)?)?
    {
        return Ok(Some(folder));
    }
    sibling_report(root)
}

fn locate_semantic_model(root: &Path, report: Option<&Path>) -> ServiceResult<Option<PathBuf>> {
    if let Some(report) = report {
        let definition = report.join("definition.pbir");
        if is_file(root, &definition)? {
            let definition = read_json(&definition)?;
            if definition
                .pointer("/datasetReference/byConnection")
                .is_some_and(Value::is_object)
            {
                return Ok(None);
            }
            if let Some(path) = definition.pointer("/datasetReference/byPath/path") {
                let path = path.as_str().ok_or_else(|| {
                    project_error("The report does not say where its semantic model is.")
                })?;
                return resolve_contained_part(root, report, path).map(Some);
            }
        }
    }
    only_sibling(
        &sorted_entries(root)?,
        &[".semanticmodel", ".dataset"],
        "The project folder has several semantic models. Upload one project at a time.",
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tmdl_calculation_groups_use_only_safe_selections_and_keep_measures() {
        let original = r#"CALCULATE([Sales], 'Time Shift'[Period] = "Prior year")"#;
        for (selection, expected) in [("SELECTEDMEASURE()", "[Sales] - 1"), ("0", original)] {
            let node =
                |tag: &str, name: &str| SourceNode::power_bi(name.into(), "datasource", tag, name);
            let mut model = node("semantic_model", "Demo");
            let mut sales = node("table", "Facts");
            let mut measure = node("measure", "Prior");
            measure
                .attributes
                .insert("expression".into(), original.into());
            sales.children.push(measure);
            let mut time = node("table", "Time Shift");
            let mut group = node("calculation_group", "Time Shift");
            group.attributes = object(json!({
                "columns": [["Period", "Name"], ["Order", "Ordinal"]],
                "items": [["Prior year", "SELECTEDMEASURE() - 1"]],
                "selections": [selection]
            }));
            time.children = vec![group.clone(), node("column", "Period")];
            let mut other = node("table", "Other");
            other.children = vec![group, node("measure", "Sales")];
            model.children = vec![sales, time, other];
            assert_eq!(
                take_tmdl_groups(&mut model).unwrap(),
                ["Time Shift", "Other"]
            );
            assert_eq!(model.children.len(), 2);
            assert_eq!(
                model.children[0].children[0].attributes["expression"],
                expected
            );
            assert_eq!(model.children[1].children.len(), 1);
            assert_eq!(model.children[1].children[0].name, "Sales");
        }
    }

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
    fn explicit_manifest_selects_its_own_report_and_model() {
        let directory = project("../Sales.SemanticModel");
        let root = directory.path();
        write(
            root,
            "Other.pbip",
            r#"{"artifacts":[{"report":{"path":"Other.Report"}}]}"#,
        );
        write(root, "Other.Report/definition.pbir", "{}");
        assert!(project_report(root, &root.join("source.zip")).is_err());
        let report = project_report(root, &root.join("Sales.pbip")).unwrap();
        assert_eq!(report, Some(root.join("Sales.Report")));
        assert_eq!(
            locate_semantic_model(root, report.as_deref()).unwrap(),
            Some(root.join("Sales.SemanticModel"))
        );
        write(
            root,
            "Escape.pbip",
            r#"{"artifacts":[{"report":{"path":"../outside"}}]}"#,
        );
        assert!(project_report(root, &root.join("Escape.pbip")).is_err());
    }

    #[test]
    fn only_a_stale_local_report_name_can_use_the_sole_sibling() {
        let directory = project("../Sales.SemanticModel");
        let root = directory.path();
        write(
            root,
            "Sales.pbip",
            r#"{"artifacts":[{"report":{"path":"Old.Report"}}]}"#,
        );
        assert_eq!(
            locate_report(root).unwrap(),
            Some(root.join("Sales.Report"))
        );
        write(
            root,
            "Sales.pbip",
            r#"{"artifacts":[{"report":{"path":"../Old.Report"}}]}"#,
        );
        assert!(locate_report(root).is_err());
    }

    #[test]
    fn remote_report_never_uses_a_sibling_model_cache() {
        let directory = project("../Sales.SemanticModel");
        let root = directory.path();
        write(
            root,
            "Sales.Report/definition.pbir",
            r#"{"datasetReference":{"byConnection":{}}}"#,
        );
        assert_eq!(pbip_model_cache(root).unwrap(), None);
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
