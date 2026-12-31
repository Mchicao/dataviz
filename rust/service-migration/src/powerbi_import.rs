use std::path::{Path, PathBuf};
use std::sync::Arc;

use dataviz_service_core::{ServiceError, ServiceResult};
use serde_json::Value;

use crate::archive::{
    ArchiveLimits, ArchiveReader, extract_powerbi_archive, locate_powerbi_project,
    validate_pbit_archive,
};
use crate::credentials::{
    AttributeScope, CredentialScanReport, sanitize_json_value, sanitize_source_ast, scan_artifact,
};
use crate::errors::{
    migration_input_error, pbix_extraction_failed, pbix_extraction_unavailable,
    source_security_policy_unsupported,
};
use crate::pbip::{import_pbip, pbip_model_cache};
use crate::pbit::import_pbit;
use crate::ports::{
    PbixImportFailure, PbixImporter, PowerBiImport, PowerBiProjectReader, PowerBiSourceDiagnosis,
};
use crate::source_ast::{Provenance, SourceAst};

#[derive(Clone)]
pub struct PowerBiImporter {
    pub archives: Arc<dyn ArchiveReader>,
    pub pbix: Arc<dyn PbixImporter>,
    pub projects: Arc<dyn PowerBiProjectReader>,
    pub diagnosis: Arc<dyn PowerBiSourceDiagnosis>,
    pub limits: ArchiveLimits,
}

impl PowerBiImporter {
    pub fn import_source(
        &self,
        source: &Path,
        suffix: &str,
        workspace: &Path,
    ) -> ServiceResult<(PowerBiImport, Option<PathBuf>)> {
        let archives = self.archives.as_ref();
        let (document, report, cache) = if suffix == ".pbit" {
            validate_pbit_archive(archives, source, self.limits)?;
            let (document, report) = self.import_with_security(source, |importer| {
                import_pbit(
                    importer.archives.as_ref(),
                    importer.pbix.as_ref(),
                    source,
                    workspace,
                    importer.limits,
                )
            })?;
            (document, report, None)
        } else {
            let expanded = workspace.join("powerbi-project");
            extract_powerbi_archive(archives, source, &expanded, self.limits)?;
            let project = locate_powerbi_project(&expanded)?;
            let (document, report) = self.import_with_security(&project, |importer| {
                import_pbip(
                    importer.projects.as_ref(),
                    importer.pbix.as_ref(),
                    source,
                    &project,
                    workspace,
                    importer.limits,
                )
            })?;
            let cache = pbip_model_cache(&project)?;
            (document, report, cache)
        };
        let import = PowerBiImport {
            source_ast: document,
            credential_report: report,
            hydration: None,
        };
        Ok((import, cache))
    }

    fn import_with_security(
        &self,
        source: &Path,
        import: impl FnOnce(&Self) -> ServiceResult<SourceAst>,
    ) -> ServiceResult<(SourceAst, CredentialScanReport)> {
        let files = scan_artifact(self.archives.as_ref(), source)?;
        let (document, tree) = sanitize_source_ast(import(self)?, AttributeScope::All)?;
        let (document, sources) = self.with_data_sources(document)?;
        let mut report = files.with_findings_from(&tree).with_findings_from(&sources);
        report.redactions += tree.redactions + sources.redactions;
        Ok((document, report))
    }

    fn with_data_sources(
        &self,
        mut document: SourceAst,
    ) -> ServiceResult<(SourceAst, CredentialScanReport)> {
        let provenance = document
            .provenance
            .as_ref()
            .map_or(Value::Null, Provenance::to_value);
        let mut sources = self.diagnosis.diagnose_sources(&document.root)?;
        for source in &mut sources {
            source
                .as_object_mut()
                .ok_or_else(|| ServiceError::internal("source diagnosis must be an object"))?
                .insert("provenance".into(), provenance.clone());
        }
        let (sources, report) =
            sanitize_json_value(&Value::Array(sources), "metadata.data_sources")?;
        document.metadata.insert("data_sources".into(), sources);
        Ok((document, report))
    }
}

pub fn pbix_failure(failure: PbixImportFailure) -> ServiceError {
    match failure {
        PbixImportFailure::AnalyzerUnavailable => pbix_extraction_unavailable(),
        PbixImportFailure::Model { reason } => match reason.as_str() {
            "pbix_model_security" => source_security_policy_unsupported(),
            "pbix_model_worker_failed" => pbix_extraction_unavailable(),
            _ => pbix_extraction_failed(),
        },
        PbixImportFailure::Invalid => {
            migration_input_error("ARCHIVE", "The PBIX archive is invalid or unsupported.")
        }
        PbixImportFailure::Service(error) => error,
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use serde_json::json;

    use super::*;
    use crate::archive::{ArchiveDirectory, ArchiveEntry, ArchiveError, ZIP_DEFLATED};
    use crate::ir_compiler::compile_powerbi_ast;
    use crate::ports::{DaxBatch, DaxLowering, HydrationLimits, TemplateReport};
    use crate::source_ast::SourceNode;

    struct Template(Vec<u8>);

    impl ArchiveReader for Template {
        fn directory(&self, _: &Path, _: u64, _: u64) -> Result<ArchiveDirectory, ArchiveError> {
            Ok(ArchiveDirectory {
                entries: vec![ArchiveEntry {
                    name: "DataModelSchema".into(),
                    original_name: "DataModelSchema".into(),
                    is_dir: false,
                    size: self.0.len() as u64,
                    encrypted: false,
                    compression_method: ZIP_DEFLATED,
                }],
                declared_entries: 1,
                directory_bytes: 0,
            })
        }

        fn read(&self, _: &Path, _: usize, max_bytes: u64) -> Result<Vec<u8>, ArchiveError> {
            if self.0.len() as u64 > max_bytes {
                return Err(ArchiveError::TooLarge);
            }
            Ok(self.0.clone())
        }

        fn extract(&self, _: &Path, _: usize, _: &Path, _: u64) -> Result<u64, ArchiveError> {
            Err(ArchiveError::Unsupported)
        }
    }

    struct NoSources;

    #[async_trait::async_trait]
    impl PbixImporter for NoSources {
        fn read_template_report(
            &self,
            _: &Path,
            _: ArchiveLimits,
            _: Option<&SourceNode>,
        ) -> ServiceResult<Option<TemplateReport>> {
            Ok(None)
        }

        fn read_project_report(
            &self,
            _: &Path,
            _: ArchiveLimits,
            _: Option<&SourceNode>,
        ) -> ServiceResult<Option<TemplateReport>> {
            Ok(None)
        }

        async fn import_pbix_with_security(
            &self,
            _: &Path,
            _: &Path,
            _: ArchiveLimits,
            _: &HydrationLimits,
            _: &Path,
        ) -> Result<PowerBiImport, PbixImportFailure> {
            Err(PbixImportFailure::Invalid)
        }
    }

    impl PowerBiProjectReader for NoSources {
        fn read_semantic_model(&self, _: &Path) -> ServiceResult<SourceNode> {
            Err(ServiceError::internal("not expected in this test"))
        }
    }

    impl PowerBiSourceDiagnosis for NoSources {
        fn diagnose_sources(&self, _: &SourceNode) -> ServiceResult<Vec<Value>> {
            Ok(Vec::new())
        }
    }

    impl DaxLowering for NoSources {
        fn compile_batch(&self, batch: &DaxBatch) -> ServiceResult<Vec<Option<Value>>> {
            Ok(vec![None; batch.formulas.len()])
        }

        fn lower_context(
            &self,
            model: Value,
            notes: Vec<String>,
            _: Option<&str>,
        ) -> ServiceResult<(Value, Vec<String>)> {
            Ok((model, notes))
        }
    }

    fn import_schema(schema: Vec<u8>, max_expanded_bytes: u64) -> ServiceResult<PowerBiImport> {
        let workspace = tempfile::tempdir().unwrap();
        let source = workspace.path().join("source.pbit");
        fs::write(&source, b"template").unwrap();
        let importer = PowerBiImporter {
            archives: Arc::new(Template(schema)),
            pbix: Arc::new(NoSources),
            projects: Arc::new(NoSources),
            diagnosis: Arc::new(NoSources),
            limits: ArchiveLimits {
                max_files: 10,
                max_expanded_bytes,
            },
        };
        importer
            .import_source(&source, ".pbit", workspace.path())
            .map(|(import, _)| import)
    }

    fn little_endian(text: &str) -> Vec<u8> {
        text.encode_utf16().flat_map(u16::to_le_bytes).collect()
    }

    #[test]
    fn model_schemas_import_from_every_text_encoding() {
        let text = json!({"model": {"tables": [{"name": "Año 売上"}]}}).to_string();
        for schema in [
            little_endian(&text),
            little_endian(&format!("\u{feff}{text}")),
            text.clone().into_bytes(),
            format!("\u{feff}{text}").into_bytes(),
        ] {
            let import = import_schema(schema, 4096).unwrap();
            let model = &import.source_ast.root.children[0];
            assert_eq!(model.name, "DataModelSchema");
            assert_eq!(model.children[0].name, "Año 売上");
        }
        for schema in [&b"\xff\xfe{"[..], b"\xff\xfe\x00\xd8", b"{\xff}", b"{"] {
            assert!(import_schema(schema.to_vec(), 4096).is_err());
        }
    }

    #[test]
    fn the_size_limit_covers_the_decoded_model_schema() {
        let text = json!({"model": {"tables": [{"name": "売".repeat(200)}]}}).to_string();
        let schema = little_endian(&format!("\u{feff}{text}"));
        assert!(schema.len() < text.len());
        assert!(import_schema(schema.clone(), text.len() as u64).is_ok());
        assert!(import_schema(schema, text.len() as u64 - 1).is_err());
    }

    #[test]
    fn redacted_template_credentials_are_reported_once() {
        let schema = json!({"model": {
            "tables": [{"name": "Sales", "columns": [{"name": "Region", "dataType": "string"}]}],
            "expressions": [
                {"name": "Feed", "kind": "m", "expression": "https://fakeuser:fakepass@example.invalid/data"},
                {"name": "Header", "kind": "m", "expression": "Bearer fake-bearer-value"},
                {"name": "Page", "kind": "m", "expression": "https://example.invalid/?token=fake-query-value"},
            ],
        }});
        let import = import_schema(little_endian(&schema.to_string()), 4096).unwrap();
        let report = import.credential_report.to_value();
        assert_eq!(report["status"], "warning");
        assert_eq!(report["finding_count"], 9);
        assert_eq!(report["redaction_count"], 9);

        let expressions: Vec<_> = import.source_ast.root.children[0].children[1..]
            .iter()
            .map(|node| node.attributes["expression"].as_str().unwrap())
            .collect();
        assert_eq!(
            expressions,
            [
                "https://[REDACTED]@example.invalid/data",
                "Bearer [REDACTED]",
                "https://example.invalid/?token=[REDACTED]",
            ]
        );
        let (model, notes) = compile_powerbi_ast(&import.source_ast, &NoSources).unwrap();
        for stored in [
            import.source_ast.to_json().unwrap(),
            report.to_string(),
            model.to_string(),
            notes.join("\n"),
        ] {
            assert!(!stored.contains("[REDACTED]]"));
            for secret in [
                "fakeuser",
                "fakepass",
                "fake-bearer-value",
                "fake-query-value",
            ] {
                assert!(!stored.contains(secret));
            }
        }
    }

    #[test]
    fn diagnosed_sources_keep_new_findings_and_do_not_corrupt_redacted_tokens() {
        struct EchoDiagnosis;

        impl PowerBiSourceDiagnosis for EchoDiagnosis {
            fn diagnose_sources(&self, root: &SourceNode) -> ServiceResult<Vec<Value>> {
                let expr = root.children[0].children[1].attributes["expression"].clone();
                Ok(vec![
                    json!({"url": expr, "password": "[REDACTED]"}),
                    json!({"url": "https://example.invalid/?token=[REDACTED]leaked"}),
                ])
            }
        }

        let schema = json!({"model": {
            "tables": [{"name": "Sales", "columns": [{"name": "Region", "dataType": "string"}]}],
            "expressions": [
                {"name": "Page", "kind": "m", "expression": "https://example.invalid/?token=fake-query-value"},
            ],
        }});
        let workspace = tempfile::tempdir().unwrap();
        let source = workspace.path().join("source.pbit");
        fs::write(&source, b"template").unwrap();
        let importer = PowerBiImporter {
            archives: Arc::new(Template(little_endian(&schema.to_string()))),
            pbix: Arc::new(NoSources),
            projects: Arc::new(NoSources),
            diagnosis: Arc::new(EchoDiagnosis),
            limits: ArchiveLimits {
                max_files: 10,
                max_expanded_bytes: 4096,
            },
        };
        let (import, _) = importer
            .import_source(&source, ".pbit", workspace.path())
            .unwrap();
        let sources = import.source_ast.metadata["data_sources"]
            .as_array()
            .unwrap();
        assert_eq!(
            sources[0]["url"],
            "https://example.invalid/?token=[REDACTED]"
        );
        assert_eq!(sources[0]["password"], "[REDACTED]");
        assert_eq!(
            sources[1]["url"],
            "https://example.invalid/?token=[REDACTED]"
        );
        let stored = import.source_ast.to_json().unwrap();
        assert!(!stored.contains("[REDACTED]]"));
        assert!(!stored.contains("leaked"));
        assert!(
            import
                .credential_report
                .findings
                .iter()
                .any(|finding| finding.source == "metadata.data_sources")
        );
        assert_eq!(
            import
                .credential_report
                .findings
                .iter()
                .filter(|finding| finding.source == "metadata.data_sources")
                .count(),
            1
        );
    }

    #[test]
    fn model_failures_keep_their_public_error_codes() {
        let code = |reason: &str| {
            pbix_failure(PbixImportFailure::Model {
                reason: reason.into(),
            })
            .code
        };
        assert_eq!(
            code("pbix_model_security"),
            "SOURCE_SECURITY_POLICY_UNSUPPORTED"
        );
        assert_eq!(
            code("pbix_model_worker_failed"),
            "PBIX_EXTRACTION_UNAVAILABLE"
        );
        assert_eq!(code("pbix_model_invalid"), "PBIX_EXTRACTION_FAILED");
        assert_eq!(
            pbix_failure(PbixImportFailure::Invalid).code,
            "MIGRATION_INPUT_ARCHIVE"
        );
    }
}
