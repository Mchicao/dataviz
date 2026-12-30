use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

use dataviz_credential_safety::{
    Finding, MAX_FILE_BYTES, PROTOCOL, REDACTED, execute_bytes, sanitize_text, scan_files,
};
use dataviz_service_core::{ServiceError, ServiceResult};
use serde_json::{Map, Value, json};

use crate::archive::ArchiveReader;
use crate::paths::{path_name, posix_relative, suffix};
use crate::source_ast::{SourceAst, SourceNode};

const ARCHIVE_SUFFIXES: [&str; 3] = [".pbit", ".zip", ".twbx"];
const TEXT_SUFFIXES: [&str; 14] = [
    ".json", ".xml", ".twb", ".tmdl", ".m", ".pq", ".txt", ".yaml", ".yml", ".query", ".config",
    ".js", ".ts", ".csv",
];
const KEY_BATCH_ITEMS: usize = 50_000;
const KEY_BATCH_BYTES: usize = 1024 * 1024;

#[derive(Debug, Clone, Default, PartialEq)]
pub struct CredentialScanReport {
    pub findings: Vec<Finding>,
    pub scanned_files: usize,
    pub redactions: usize,
    pub skipped_files: usize,
}

impl CredentialScanReport {
    pub fn status(&self) -> &'static str {
        if !self.findings.is_empty() {
            "warning"
        } else if self.skipped_files > 0 {
            "incomplete"
        } else {
            "clean"
        }
    }

    pub fn to_value(&self) -> Value {
        json!({
            "status": self.status(),
            "has_credential_risk": !self.findings.is_empty(),
            "finding_count": self.findings.len(),
            "redaction_count": self.redactions,
            "scanned_file_count": self.scanned_files,
            "skipped_file_count": self.skipped_files,
            "sanitized": true,
            "findings": self.findings.iter().map(finding_value).collect::<Vec<_>>(),
        })
    }

    pub fn with_findings_from(mut self, other: &Self) -> Self {
        self.findings.extend(other.findings.iter().cloned());
        self.findings = unique_findings(self.findings);
        self
    }
}

fn finding_value(finding: &Finding) -> Value {
    json!({
        "kind": finding.kind,
        "severity": finding.severity,
        "source": finding.source,
        "line": finding.line,
        "message": finding.message,
    })
}

fn unique_findings(findings: Vec<Finding>) -> Vec<Finding> {
    let mut seen = HashSet::new();
    findings
        .into_iter()
        .filter(|finding| {
            seen.insert((
                finding.kind,
                finding.source.clone(),
                finding.line,
                finding.message.clone(),
            ))
        })
        .collect()
}

fn blank(value: &Value) -> bool {
    match value {
        Value::Null | Value::Bool(false) => true,
        Value::String(text) => text.is_empty(),
        Value::Number(number) => number.as_f64() == Some(0.0),
        _ => false,
    }
}

#[derive(Default)]
pub struct Sanitizer {
    sensitive: HashSet<String>,
}

impl Sanitizer {
    pub fn for_values<'a>(values: impl IntoIterator<Item = &'a Value>) -> ServiceResult<Self> {
        let mut keys = HashSet::new();
        for value in values {
            collect_keys(value, &mut keys);
        }
        Self::from_keys(keys)
    }

    pub fn for_tree(root: &SourceNode, metadata: &Map<String, Value>) -> ServiceResult<Self> {
        let mut keys = HashSet::new();
        for node in root.walk() {
            collect_map_keys(&node.attributes, &mut keys);
            if let Some(payload) = &node.raw_payload {
                collect_map_keys(payload, &mut keys);
            }
        }
        collect_map_keys(metadata, &mut keys);
        Self::from_keys(keys)
    }

    fn from_keys(keys: HashSet<&str>) -> ServiceResult<Self> {
        let mut sensitive = HashSet::new();
        let mut batch = Vec::new();
        let mut bytes = 0;
        for key in keys {
            if batch.len() >= KEY_BATCH_ITEMS || bytes + key.len() > KEY_BATCH_BYTES {
                classify_keys(&batch, &mut sensitive)?;
                batch.clear();
                bytes = 0;
            }
            bytes += key.len();
            batch.push(key);
        }
        classify_keys(&batch, &mut sensitive)?;
        Ok(Self { sensitive })
    }

    pub fn sanitize(&self, value: &Value, source: &str) -> (Value, CredentialScanReport) {
        let mut report = CredentialScanReport::default();
        let safe = self.visit(value, source, &mut report);
        report.findings = unique_findings(report.findings);
        (safe, report)
    }

    pub fn sanitize_map(
        &self,
        value: &Map<String, Value>,
        source: &str,
    ) -> (Map<String, Value>, CredentialScanReport) {
        let mut report = CredentialScanReport::default();
        let safe = self.visit_map(value, source, &mut report);
        report.findings = unique_findings(report.findings);
        (safe, report)
    }

    fn visit(&self, value: &Value, source: &str, report: &mut CredentialScanReport) -> Value {
        match value {
            Value::String(text) => {
                let (safe, text_report) = sanitize_text(text, source);
                report.findings.extend(text_report.findings);
                report.redactions += text_report.redactions;
                Value::String(safe)
            }
            Value::Array(items) => items
                .iter()
                .map(|item| self.visit(item, source, report))
                .collect(),
            Value::Object(fields) => Value::Object(self.visit_map(fields, source, report)),
            other => other.clone(),
        }
    }

    fn visit_map(
        &self,
        fields: &Map<String, Value>,
        source: &str,
        report: &mut CredentialScanReport,
    ) -> Map<String, Value> {
        fields
            .iter()
            .map(|(key, child)| {
                if self.sensitive.contains(key) && !blank(child) && child.as_str() != Some(REDACTED)
                {
                    report.redactions += 1;
                    report.findings.push(Finding {
                        kind: "sensitive_field",
                        severity: "high",
                        source: source.to_owned(),
                        line: None,
                        message: format!(
                            "Possible embedded credential in field '{key}'. The value was redacted."
                        ),
                    });
                    return (key.clone(), Value::String(REDACTED.into()));
                }
                (key.clone(), self.visit(child, source, report))
            })
            .collect()
    }
}

fn collect_keys<'a>(value: &'a Value, keys: &mut HashSet<&'a str>) {
    match value {
        Value::Array(items) => items.iter().for_each(|item| collect_keys(item, keys)),
        Value::Object(fields) => collect_map_keys(fields, keys),
        _ => {}
    }
}

fn collect_map_keys<'a>(fields: &'a Map<String, Value>, keys: &mut HashSet<&'a str>) {
    for (key, child) in fields {
        keys.insert(key);
        collect_keys(child, keys);
    }
}

fn classify_keys(keys: &[&str], sensitive: &mut HashSet<String>) -> ServiceResult<()> {
    if keys.is_empty() {
        return Ok(());
    }
    let mut nodes = vec![json!(["d", keys, vec![false; keys.len()]])];
    nodes.resize(keys.len() + 1, json!(["o"]));
    let request = json!({
        "protocol": PROTOCOL,
        "op": "sanitize_json_value",
        "source": "artifact",
        "nodes": nodes,
    });
    let request = serde_json::to_vec(&request).map_err(ServiceError::internal)?;
    let response: Value =
        serde_json::from_slice(&execute_bytes(&request)).map_err(ServiceError::internal)?;
    let decisions = response["result"]["nodes"]
        .as_array()
        .filter(|nodes| nodes.len() == keys.len() + 1)
        .ok_or_else(|| ServiceError::internal("credential key classification failed"))?;
    for (key, decision) in keys.iter().zip(&decisions[1..]) {
        if decision[0] == "s" {
            sensitive.insert((*key).to_owned());
        }
    }
    Ok(())
}

pub fn sanitize_json_value(
    value: &Value,
    source: &str,
) -> ServiceResult<(Value, CredentialScanReport)> {
    Ok(Sanitizer::for_values([value])?.sanitize(value, source))
}

struct FileScan {
    report: CredentialScanReport,
}

impl FileScan {
    fn admit(&mut self, source: String, raw: Vec<u8>) {
        let scanned = scan_files(&[(source, raw)]);
        self.report.findings.extend(scanned.findings);
        self.report.scanned_files += scanned.scanned_files;
        self.report.redactions += scanned.redactions;
        self.report.skipped_files += scanned.skipped_files;
    }

    fn skip(&mut self) {
        self.report.skipped_files += 1;
    }

    fn finish(mut self) -> CredentialScanReport {
        self.report.findings = unique_findings(self.report.findings);
        self.report
    }
}

pub fn scan_artifact(
    reader: &dyn ArchiveReader,
    path: &Path,
) -> ServiceResult<CredentialScanReport> {
    let mut scan = FileScan {
        report: CredentialScanReport::default(),
    };
    let name = path_name(path);
    if path.is_file() && ARCHIVE_SUFFIXES.contains(&suffix(&name).as_str()) {
        let unreadable = |_| ServiceError::internal("credential scan could not read the archive");
        let directory = reader
            .directory(path, u64::MAX, u64::MAX)
            .map_err(unreadable)?;
        for (index, entry) in directory.files() {
            if !scannable(&entry.name, entry.size) {
                scan.skip();
                continue;
            }
            let raw = reader
                .read(path, index, MAX_FILE_BYTES as u64)
                .map_err(unreadable)?;
            scan.admit(entry.name.clone(), raw);
        }
        return Ok(scan.finish());
    }
    if path.is_file() {
        scan_file(path, name, &mut scan)?;
    } else if path.is_dir() {
        let mut files = Vec::new();
        collect_files(path, &mut files).map_err(ServiceError::internal)?;
        files.sort();
        for file in files {
            let source = posix_relative(&file, path).unwrap_or_else(|| path_name(&file));
            scan_file(&file, source, &mut scan)?;
        }
    } else {
        scan.skip();
    }
    Ok(scan.finish())
}

fn scannable(name: &str, size: u64) -> bool {
    size <= MAX_FILE_BYTES as u64 && TEXT_SUFFIXES.contains(&suffix(name).as_str())
}

fn scan_file(path: &Path, source: String, scan: &mut FileScan) -> ServiceResult<()> {
    let metadata = fs::symlink_metadata(path).map_err(ServiceError::internal)?;
    if !metadata.is_file() || !scannable(&path_name(path), metadata.len()) {
        scan.skip();
        return Ok(());
    }
    scan.admit(source, fs::read(path).map_err(ServiceError::internal)?);
    Ok(())
}

fn collect_files(root: &Path, files: &mut Vec<PathBuf>) -> std::io::Result<()> {
    let mut pending = vec![root.to_owned()];
    while let Some(directory) = pending.pop() {
        for entry in fs::read_dir(directory)? {
            let entry = entry?;
            if entry.file_type()?.is_dir() {
                pending.push(entry.path());
            } else {
                files.push(entry.path());
            }
        }
    }
    Ok(())
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum AttributeScope {
    All,
    Connections,
}

pub fn sanitize_source_ast(
    document: SourceAst,
    scope: AttributeScope,
) -> ServiceResult<(SourceAst, CredentialScanReport)> {
    let sanitizer = Sanitizer::for_tree(&document.root, &document.metadata)?;
    let mut report = CredentialScanReport::default();
    let prefix = document.root.name.clone();
    let root = sanitize_node(&sanitizer, document.root, &prefix, scope, &mut report);
    let (metadata, metadata_report) = sanitizer.sanitize_map(&document.metadata, "metadata");
    report.findings.extend(metadata_report.findings);
    report.redactions += metadata_report.redactions;
    report.findings = unique_findings(report.findings);
    let sanitized = SourceAst {
        root,
        metadata,
        ..document
    };
    sanitized.validate().map_err(ServiceError::internal)?;
    Ok((sanitized, report))
}

fn sanitize_node(
    sanitizer: &Sanitizer,
    node: SourceNode,
    prefix: &str,
    scope: AttributeScope,
    report: &mut CredentialScanReport,
) -> SourceNode {
    let mut absorb = |nested: CredentialScanReport| {
        report.findings.extend(nested.findings);
        report.redactions += nested.redactions;
    };
    let covered = scope == AttributeScope::All
        || node.kind == "relationship"
        || matches!(node.origin_tag.as_str(), "relation" | "connection");
    let attributes = if covered {
        let (safe, nested) =
            sanitizer.sanitize_map(&node.attributes, &format!("{prefix}.attributes"));
        absorb(nested);
        safe
    } else {
        node.attributes
    };
    let raw_payload = node.raw_payload.map(|payload| {
        let (safe, nested) = sanitizer.sanitize_map(&payload, &format!("{prefix}.raw_payload"));
        absorb(nested);
        safe
    });
    let children = node
        .children
        .into_iter()
        .map(|child| {
            let prefix = format!("{prefix}.{}", child.name);
            sanitize_node(sanitizer, child, &prefix, scope, report)
        })
        .collect();
    SourceNode {
        attributes,
        raw_payload,
        children,
        node_id: node.node_id,
        kind: node.kind,
        origin_kind: node.origin_kind,
        origin_tag: node.origin_tag,
        name: node.name,
    }
}
