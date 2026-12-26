use std::fs;
use std::path::Path;

use dataviz_service_core::{ServiceError, ServiceResult};
use serde_json::{Map, Value, json};
use tableau_importer::{MAX_XML_BYTES, PROTOCOL, import_request};

use crate::analyzers::sanitize_artifact_path;
use crate::archive::ArchiveReader;
use crate::credentials::{
    AttributeScope, CredentialScanReport, sanitize_source_ast, scan_artifact,
};
use crate::dataset::file_identity;
use crate::paths::{path_name, stem};
use crate::ports::TableauPackage;
use crate::source_ast::{Provenance, SourceAst, TABLEAU};

pub fn open_tableau_package(
    source: &Path,
    extracted: Option<(&Path, &Path)>,
) -> ServiceResult<TableauPackage> {
    let (workbook, data_root) =
        extracted.unwrap_or_else(|| (source, source.parent().unwrap_or(source)));
    Ok(TableauPackage {
        source_path: source.to_owned(),
        workbook_path: workbook.to_owned(),
        data_root: data_root.to_owned(),
        artifact_hash: file_identity(source)?.0,
    })
}

pub fn import_package(package: &TableauPackage, workspace_root: &Path) -> ServiceResult<SourceAst> {
    let raw = fs::read(&package.workbook_path).map_err(ServiceError::internal)?;
    if raw.len() > MAX_XML_BYTES {
        return Err(import_failure("input_limit"));
    }
    let raw = raw
        .strip_prefix(b"\xef\xbb\xbf")
        .map(<[u8]>::to_vec)
        .unwrap_or(raw);
    let xml = String::from_utf8(raw).map_err(|_| import_failure("unsupported_encoding"))?;
    let source_name = path_name(&package.source_path);
    let artifact_path = sanitize_artifact_path(&package.source_path, workspace_root)
        .map_err(|_| import_failure("artifact_path"))?;
    let provenance = Provenance::new(artifact_path, package.artifact_hash.clone(), TABLEAU);
    let request = serde_json::to_vec(&json!({
        "protocol": PROTOCOL,
        "xml": xml,
        "workbook_name": stem(&source_name),
        "source_name": source_name,
        "provenance": provenance.to_value(),
    }))
    .map_err(ServiceError::internal)?;
    let document = import_request(&request).map_err(import_failure)?;
    let document = SourceAst::from_value(document).map_err(ServiceError::internal)?;
    let metadata = Map::from_iter([("source_name".to_owned(), Value::String(source_name))]);
    if document.origin_kind != TABLEAU
        || document.provenance.as_ref() != Some(&provenance)
        || document.metadata != metadata
    {
        return Err(import_failure("identity_mismatch"));
    }
    Ok(document)
}

fn import_failure(code: &'static str) -> ServiceError {
    ServiceError::internal(format!("Rust Tableau import failed: {code}"))
}

pub fn import_tableau_with_security(
    reader: &dyn ArchiveReader,
    package: &TableauPackage,
    workspace_root: &Path,
) -> ServiceResult<(SourceAst, CredentialScanReport)> {
    let extracted = package.workbook_path != package.source_path
        && package.data_root.is_dir()
        && package.workbook_path.starts_with(&package.data_root);
    let target = if extracted {
        &package.data_root
    } else {
        &package.workbook_path
    };
    let files = scan_artifact(reader, target)?;
    let document = import_package(package, workspace_root)?;
    let (document, tree) = sanitize_source_ast(document, AttributeScope::Connections)?;
    let mut report = files.with_findings_from(&tree);
    report.redactions += tree.redactions;
    Ok((document, report))
}
