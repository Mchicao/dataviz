use std::collections::BTreeMap;

use dataviz_service_core::{ServiceError, ServiceResult};
use serde_json::{Value, json};

use crate::dataset::Datasets;
use crate::errors::{is_migration_input, migration_input_error};
use crate::ir_compiler::{items, text};
use crate::notices::{lasting, listed};
use crate::pbip_view;
use crate::ports::{PbipData, PbipFile, PbipProjectBuilder, PbipProjectRequest, SharedTables};
use crate::tableau_job::unexported;
use crate::tableau_titles::FieldTitles;

pub const MAX_PROJECT_BYTES: usize = 128 << 20;
pub const MAX_MODEL_BYTES: usize = 10 << 20;
const MAX_ROWS: usize = 5_000_000;
const MAX_CELLS: usize = 10_000_000;
const MAX_STORED_BYTES: u64 = 256 << 20;
const UNSUPPORTED_PROJECT: &str = "MIGRATION_INPUT_UNSUPPORTED";
const NOTICE: &str = "POWER_BI_EXPORT_NOTE";

pub struct ExportedVersion<'a> {
    pub semantic_model: &'a Value,
    pub presentation: &'a Value,
    pub interaction: &'a Value,
    pub render_plan: &'a Value,
    pub datasets: &'a Datasets,
    pub display_name: &'a str,
}

pub(crate) struct ExportOrigin<'a> {
    pub data: PbipData,
    pub tables: Option<SharedTables>,
    pub name: &'a str,
    pub relationship_strategy: &'a str,
    pub titles: &'a FieldTitles,
}

#[derive(Debug, Clone, Copy)]
pub struct StoredTable {
    pub rows: usize,
    pub columns: usize,
    pub bytes: u64,
}

pub struct ExportedProject {
    pub files: Vec<PbipFile>,
    pub notices: Value,
}

fn refused(reason: &str, message: impl Into<String>) -> ServiceError {
    let mut error = ServiceError::new(message, 409, format!("POWER_BI_EXPORT_{reason}"));
    error.correlation_id.clear();
    error
}

pub fn nothing_to_export() -> ServiceError {
    refused("EMPTY", "This version has no dashboard to export.")
}

pub fn unsupported_project(cause: &str) -> ServiceError {
    migration_input_error("UNSUPPORTED", cause)
}

pub fn too_large() -> ServiceError {
    refused(
        "TOO_LARGE",
        "The dashboard has too much data for a Power BI file. The limit is 5 million rows, 10 million values, 128 MiB of project files and 10 MiB of compressed data, the most that Power BI Desktop opens.",
    )
}

pub fn check(semantic_model: &Value, tables: &BTreeMap<String, StoredTable>) -> ServiceResult<()> {
    if !items(semantic_model, "rls_intents").is_empty() {
        return Err(refused(
            "ROW_SECURITY",
            "This dashboard limits which rows each person can see. A Power BI file would carry every row, so it cannot be downloaded.",
        ));
    }
    let missing: Vec<&str> = items(semantic_model, "entities")
        .iter()
        .filter(|entity| !items(entity, "fields").is_empty())
        .map(|entity| text(entity, "name"))
        .filter(|name| !tables.contains_key(*name))
        .collect();
    if !missing.is_empty() {
        return Err(refused(
            "DATA_NOT_LOADED",
            format!("Load the data of these tables first: {}.", listed(&missing)),
        ));
    }
    let total =
        |size: fn(&StoredTable) -> usize| tables.values().map(size).fold(0, usize::saturating_add);
    let bytes = tables
        .values()
        .fold(0, |sum: u64, table| sum.saturating_add(table.bytes));
    if total(|table| table.rows) > MAX_ROWS
        || total(|table| table.rows.saturating_mul(table.columns)) > MAX_CELLS
        || bytes > MAX_STORED_BYTES
    {
        return Err(too_large());
    }
    Ok(())
}

pub(crate) async fn build(
    projects: &dyn PbipProjectBuilder,
    version: &ExportedVersion<'_>,
    origin: ExportOrigin<'_>,
) -> ServiceResult<(Vec<PbipFile>, Vec<Value>)> {
    let view = pbip_view::exported(version.presentation, version.render_plan);
    let built = projects
        .build_project(PbipProjectRequest {
            data: origin.data,
            tables: origin.tables,
            semantic_model: version.semantic_model,
            datasets: version.datasets,
            origin: origin.name,
            presentation: &view,
            interaction: version.interaction,
            display_name: version.display_name,
            relationship_strategy: origin.relationship_strategy,
        })
        .await?;
    let mut notices = unexported(version.semantic_model, version.presentation);
    notices.extend(pbip_view::notices(
        &built.notes,
        origin.titles,
        version.presentation,
        version.render_plan,
    ));
    if origin.data == PbipData::Migration {
        for notice in notices.iter_mut().filter_map(Value::as_object_mut) {
            notice.remove("params");
        }
    }
    Ok((built.files, notices))
}

pub async fn export_version(
    projects: &dyn PbipProjectBuilder,
    version: ExportedVersion<'_>,
    diagnostics: &[Value],
    tables: Option<SharedTables>,
) -> ServiceResult<ExportedProject> {
    let origin = ExportOrigin {
        data: if tables.is_some() {
            PbipData::Download
        } else {
            PbipData::Summary
        },
        tables,
        name: "unknown",
        relationship_strategy: "",
        titles: &FieldTitles::described(version.semantic_model),
    };
    let (files, changes) = build(projects, &version, origin).await.map_err(|problem| {
        if is_migration_input(&problem.code) {
            let cause = if problem.code == UNSUPPORTED_PROJECT {
                format!(": {}", problem.message)
            } else {
                String::new()
            };
            refused(
                "UNSUPPORTED",
                format!(
                    "The dashboard uses a calculation or feature that cannot be exported to Power BI{cause}."
                ),
            )
        } else {
            problem
        }
    })?;
    let mut notices: Vec<Value> = changes
        .iter()
        .map(|change| json!({"code": NOTICE, "message": change["message"], "params": change["params"]}))
        .collect();
    let earlier: Vec<Value> = diagnostics
        .iter()
        .filter(|diagnostic| text(diagnostic, "code") != "VISUAL_ROWS_LIMITED")
        .cloned()
        .collect();
    if let Value::Array(earlier) = lasting(&earlier) {
        notices.extend(earlier);
    }
    Ok(ExportedProject {
        files,
        notices: Value::Array(notices),
    })
}

#[cfg(test)]
mod tests {
    use async_trait::async_trait;

    use super::*;
    use crate::errors::invalid_migration_input;
    use crate::ports::{PbipNote, PbipProject};

    struct Projects {
        problem: Option<ServiceError>,
    }

    #[async_trait]
    impl PbipProjectBuilder for Projects {
        async fn build_project(
            &self,
            request: PbipProjectRequest<'_>,
        ) -> ServiceResult<PbipProject> {
            assert_eq!(request.display_name, "Sales");
            if let Some(problem) = &self.problem {
                return Err(problem.clone());
            }
            Ok(PbipProject {
                files: vec![PbipFile {
                    relative_path: "Sales.pbip".into(),
                    content: "{}".into(),
                }],
                notes: vec![PbipNote {
                    category: "formula_blank".into(),
                    source: "Calculation_7".into(),
                }],
            })
        }
    }

    fn model() -> Value {
        json!({"entities": [{"name": "orders", "fields": [{"name": "id"}]}, {"name": "people", "fields": [{"name": "id"}]}, {"name": "Only measures", "fields": []}],
            "metrics": [{"name": "Calculation_7", "description": "Margin", "expression": {"kind": "literal"}}],
            "rls_intents": []})
    }

    fn stored(rows: usize, columns: usize, bytes: u64) -> BTreeMap<String, StoredTable> {
        ["orders", "people"]
            .map(|name| {
                let table = StoredTable {
                    rows,
                    columns,
                    bytes,
                };
                (name.to_owned(), table)
            })
            .into()
    }

    #[test]
    fn a_version_that_cannot_be_exported_says_why() {
        let code = |model: &Value, tables: &BTreeMap<String, StoredTable>| {
            let error = check(model, tables).unwrap_err();
            assert_eq!(error.status, 409);
            assert!(error.correlation_id.is_empty() && !error.message.is_empty());
            (error.code, error.message)
        };
        assert!(check(&model(), &stored(2_500_000, 2, 10)).is_ok());
        for tables in [
            stored(2_500_001, 1, 10),
            stored(5_000, 1_001, 10),
            stored(1, 1, (128 << 20) + 1),
        ] {
            assert_eq!(code(&model(), &tables).0, "POWER_BI_EXPORT_TOO_LARGE");
        }
        let mut partial = stored(1, 1, 10);
        partial.remove("people");
        let (missing, message) = code(&model(), &partial);
        assert_eq!(missing, "POWER_BI_EXPORT_DATA_NOT_LOADED");
        assert!(message.contains("people") && !message.contains("orders"));
        let mut limited = model();
        limited["rls_intents"] = json!([{"name": "owner_only"}]);
        assert_eq!(code(&limited, &partial).0, "POWER_BI_EXPORT_ROW_SECURITY");
    }

    #[tokio::test]
    async fn the_download_lists_what_the_import_and_the_export_changed() {
        let (semantic, empty, datasets) = (model(), json!({}), Datasets::new());
        let version = || ExportedVersion {
            semantic_model: &semantic,
            presentation: &empty,
            interaction: &empty,
            render_plan: &empty,
            datasets: &datasets,
            display_name: "Sales",
        };
        let diagnostics = [
            json!({"code": "VISUAL_ROWS_LIMITED", "message": "rows"}),
            json!({"code": "TABLEAU_FEATURE_NOT_MIGRATED", "message": "Not migrated: a story."}),
            json!({"code": "EXTERNAL_DATA_REQUIRED", "message": "connect"}),
        ];
        let built = export_version(&Projects { problem: None }, version(), &diagnostics, None)
            .await
            .unwrap();
        assert_eq!(built.files[0].relative_path, "Sales.pbip");
        assert_eq!(
            built.notices,
            json!([
                {"code": "POWER_BI_EXPORT_NOTE", "message": "Not exported to Power BI: part of the formula of 1 calculated fields, left blank (Margin).", "params": {"kind":"formula_blank","count":1,"names":["Margin"],"more":0}},
                {"code": "TABLEAU_FEATURE_NOT_MIGRATED", "message": "Not migrated: a story."},
            ])
        );
        for (problem, ending) in [
            (invalid_migration_input("rejected"), "exported to Power BI."),
            (
                unsupported_project("column T.c"),
                "exported to Power BI: column T.c.",
            ),
        ] {
            let projects = Projects {
                problem: Some(problem),
            };
            let refused = export_version(&projects, version(), &[], None)
                .await
                .err()
                .unwrap();
            assert_eq!(refused.code, "POWER_BI_EXPORT_UNSUPPORTED");
            assert!(refused.message.ends_with(ending), "{}", refused.message);
        }
    }
}
