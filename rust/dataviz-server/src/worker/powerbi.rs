use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::Path;
use std::sync::Arc;

use super::{
    Native, blocking, cache, dax::linked_calendars, invoke, items, parquet_rows::ParquetRows,
    rejected,
};
use async_trait::async_trait;
use dataviz_powerbi_compiler as compiler;
use dataviz_powerbi_source_diagnosis as diagnosis;
use dataviz_pycompat::{
    casefold, is_printable, parse_float, py_lower, scalar_text, split_whitespace, strip, truthy,
};
use dataviz_service_core::{ServiceError, ServiceResult};
use dataviz_service_migration::{
    self as migration,
    archive::ArchiveLimits,
    dataset::MaterializedDataset,
    ports::{
        HydrationLimits, PbipData, PbipFile, PbipNote, PbipProject, PbipProjectBuilder,
        PbipProjectRequest, PbixImportFailure, PbixImporter, PowerBiCompilation, PowerBiImport,
        PowerBiProjectReader, PowerBiRenderPlanCompiler, PowerBiSourceDiagnosis, TableFiles,
        TemplateReport,
    },
    pyjson::repr_character,
    render_plan::{
        bridged_lookups, direct_lookups, filter_reach, related_lookups, row_links, spread_lookups,
        unique_keys,
    },
    source_ast::{POWER_BI, SCHEMA_VERSION as SOURCE_AST_SCHEMA_VERSION, SourceAst, SourceNode},
};
use dataviz_service_pbix as pbix;
use pbip_exporter::{self as exporter, rows::Rows};
use pbir_importer as importer;
use serde_json::{Map, Value, json};

struct Tables<'a>(&'a mut dyn TableFiles);

impl exporter::rows::TableFiles for Tables<'_> {
    fn create(&mut self, path: &str) -> std::io::Result<&mut dyn std::io::Write> {
        self.0.create(path)
    }
}

fn export_dataset(
    ds: &MaterializedDataset,
    data: PbipData,
) -> ServiceResult<exporter::model::Dataset> {
    let (columns, rows) = if data == PbipData::Summary {
        let columns = ds.schema.iter().map(|field| field.name.clone()).collect();
        (columns, Rows::Held(Vec::new()))
    } else {
        let source = ParquetRows::open(&ds.parquet_path).map_err(ServiceError::internal)?;
        (source.columns(), Rows::Read(Arc::new(source)))
    };
    Ok(exporter::model::Dataset::new(&ds.name, columns, rows))
}

#[async_trait]
impl PbipProjectBuilder for Native {
    async fn build_project(&self, request: PbipProjectRequest<'_>) -> ServiceResult<PbipProject> {
        let owned_datasets = request.datasets.clone();
        let data = request.data;
        let tables = request.tables;
        let origin = request.origin.to_owned();
        let display_name = request.display_name.to_owned();
        let relationship_strategy = request.relationship_strategy.to_owned();
        let model = request.semantic_model.clone();
        let presentation = request.presentation.clone();
        let interaction = request.interaction.clone();
        blocking(move || {
            let datasets = owned_datasets
                .iter()
                .map(|(name, ds)| Ok((name.clone(), export_dataset(ds, data)?)))
                .collect::<ServiceResult<_>>()?;
            let request = serde_json::to_vec(&json!({
                "protocol": exporter::model::PROTOCOL,
                "operation": "build_project",
                "origin": origin,
                "display_name": display_name,
                "relationship_strategy": relationship_strategy,
                "model": model,
                "presentation": presentation,
                "interaction": interaction,
            }))
            .map_err(ServiceError::internal)?;
            let mut tables = match &tables {
                Some(tables) => Some(tables.lock().map_err(ServiceError::internal)?),
                None => None,
            };
            let mut tables = tables.as_mut().map(|tables| Tables(&mut **tables));
            let project = exporter::build_project(
                &request,
                datasets,
                tables
                    .as_mut()
                    .map(|tables| tables as &mut dyn exporter::rows::TableFiles),
            )
            .map_err(|response| {
                if data == PbipData::Download && response["code"] == "output_limit" {
                    return migration::pbip_export::too_large();
                }
                let refusal = rejected(&response);
                match response["message"].as_str() {
                    Some(cause)
                        if data != PbipData::Migration && response["value_error"] == true =>
                    {
                        migration::pbip_export::unsupported_project(cause)
                    }
                    _ => refusal,
                }
            })?;
            Ok(PbipProject {
                files: project
                    .files
                    .into_iter()
                    .map(|file| PbipFile {
                        relative_path: file.relative_path,
                        content: file.content,
                    })
                    .collect(),
                notes: project
                    .approximations
                    .into_iter()
                    .map(|mut note| PbipNote {
                        category: note.remove("category").unwrap_or_default(),
                        source: note.remove("source").unwrap_or_default(),
                    })
                    .collect(),
            })
        })
        .await
    }
}

impl PowerBiProjectReader for Native {
    fn read_semantic_model(&self, folder: &Path) -> ServiceResult<SourceNode> {
        let model = importer::read_semantic_model(folder).map_err(|err| {
            let code = importer::rejection_code(err.as_ref());
            tracing::warn!(code, "powerbi_project_rejected");
            if code == "input_limit" {
                migration::errors::migration_input_error(
                    "TOO_LARGE",
                    "The semantic model of the Power BI project exceeds the import limits.",
                )
            } else {
                migration::errors::migration_input_error(
                    "PROJECT",
                    format!("The semantic model of the Power BI project could not be read: {err}"),
                )
            }
        })?;
        SourceNode::from_value(model).map_err(ServiceError::internal)
    }
}

impl PowerBiSourceDiagnosis for Native {
    fn diagnose_sources(&self, root: &SourceNode) -> ServiceResult<Vec<Value>> {
        let root_value = root.to_value();
        let request = json!({
            "protocol": "dataviz.powerbi_source_diagnosis.v1",
            "op": "diagnose_sources",
            "connector_schema_version": "1.0.0",
            "root": root_value,
        });
        let response = invoke(request, diagnosis::execute_bytes)?;
        Ok(response
            .get("entries")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default())
    }
}

fn pbix_import_failure(error: ServiceError) -> PbixImportFailure {
    if error.status == 500 {
        PbixImportFailure::Service(error)
    } else {
        PbixImportFailure::Model {
            reason: error.message,
        }
    }
}

type ReportReader = fn(
    &Path,
    &pbix::PbixImportOptions,
    Option<&pbix::SourceNode>,
) -> pbix::PbixResult<Option<pbix::TemplateReport>>;

fn report_of(
    source: &Path,
    archive: ArchiveLimits,
    model: Option<&SourceNode>,
    read: ReportReader,
) -> ServiceResult<Option<TemplateReport>> {
    let options = pbix::PbixImportOptions {
        max_archive_files: usize::try_from(archive.max_files).unwrap_or(20_000),
        max_expanded_bytes: archive.max_expanded_bytes,
        ..Default::default()
    };
    let model = model
        .map(|node| serde_json::from_value(node.to_value()))
        .transpose()
        .map_err(ServiceError::internal)?;
    let found = read(source, &options, model.as_ref()).map_err(|error| match error.code {
        pbix::PbixRejectionCode::Budget => migration::errors::migration_input_error(
            "TOO_LARGE",
            "The report exceeds the import limits.",
        ),
        _ => migration::errors::migration_input_error("ARCHIVE", "The report could not be read."),
    })?;
    found
        .map(|found| {
            let report = serde_json::to_value(&found.report).map_err(ServiceError::internal)?;
            Ok(TemplateReport {
                report: SourceNode::from_value(report).map_err(ServiceError::internal)?,
                visual_calculations: found.visual_calculations,
            })
        })
        .transpose()
}

#[async_trait]
impl PbixImporter for Native {
    fn read_template_report(
        &self,
        source: &Path,
        archive: ArchiveLimits,
        model: Option<&SourceNode>,
    ) -> ServiceResult<Option<TemplateReport>> {
        report_of(source, archive, model, pbix::import_template_report_sync)
    }

    fn read_project_report(
        &self,
        folder: &Path,
        archive: ArchiveLimits,
        model: Option<&SourceNode>,
    ) -> ServiceResult<Option<TemplateReport>> {
        report_of(folder, archive, model, pbix::import_project_report_sync)
    }

    async fn import_pbix_with_security(
        &self,
        source: &Path,
        workspace_root: &Path,
        archive: ArchiveLimits,
        hydration: &HydrationLimits,
        output_dir: &Path,
    ) -> Result<PowerBiImport, PbixImportFailure> {
        let options = pbix::PbixImportOptions {
            workspace_root: Some(workspace_root.to_owned()),
            max_archive_files: usize::try_from(archive.max_files).unwrap_or(20_000),
            max_expanded_bytes: archive.max_expanded_bytes,
            limits: cache::to_pbix_limits(hydration),
        };
        let output = pbix::import_pbix_with_security(
            source.to_owned(),
            options,
            Some(output_dir.to_owned()),
        )
        .await
        .map_err(pbix_import_failure)?;
        let source_ast = cache::from_ast_value(&output.ast).map_err(PbixImportFailure::Service)?;
        let credential_report = cache::map_pbix_scan(&output.scan);
        let mapped_hydration = cache::from_pbix_hydration(&output.hydration);
        let has_hydration =
            !mapped_hydration.datasets.is_empty() || !mapped_hydration.sources.is_empty();
        Ok(PowerBiImport {
            source_ast,
            credential_report,
            hydration: has_hydration.then_some(mapped_hydration),
        })
    }
}

const COMPILER_DESTINATION: &str = "dataviz_render";
const MAX_COMPILER_NODES: usize = 1_000_000;
const MAX_EXPRESSION_NODES: usize = 4_000_000;
const MAX_TEXT_BYTES: usize = 128 * 1024 * 1024;
const MAX_STRING_CHARS: usize = 4 * 1024 * 1024;
const MAX_JSON_NODES: usize = 8_000_000;
const MAX_JSON_DEPTH: usize = 64;

#[derive(Default)]
struct TextTables {
    fold: Map<String, Value>,
    lower: Map<String, Value>,
    escapes: Map<String, Value>,
    bytes: usize,
}

impl TextTables {
    fn admit(&mut self, value: &str) -> ServiceResult<()> {
        if value.chars().count() > MAX_STRING_CHARS {
            return Err(ServiceError::internal(
                "PowerBI compiler text budget exceeded.",
            ));
        }
        self.bytes = self.bytes.saturating_add(value.len());
        if self.bytes > MAX_TEXT_BYTES {
            return Err(ServiceError::internal(
                "PowerBI compiler request budget exceeded.",
            ));
        }
        for ch in value.chars() {
            let printable = is_printable(ch);
            if ch.is_ascii() && printable {
                continue;
            }
            let key = ch.to_string();
            if !ch.is_ascii() && !self.fold.contains_key(&key) {
                self.fold.insert(key.clone(), Value::String(casefold(&key)));
                self.lower
                    .insert(key.clone(), Value::String(py_lower(&key)));
            }
            if !printable && !self.escapes.contains_key(&key) {
                self.escapes.insert(key, Value::String(repr_character(ch)));
            }
        }
        Ok(())
    }

    fn admit_json(&mut self, value: &Value, counter: &mut usize) -> ServiceResult<()> {
        let mut pending = vec![(value, 0usize)];
        while let Some((node, depth)) = pending.pop() {
            *counter += 1;
            if *counter > MAX_JSON_NODES || depth > MAX_JSON_DEPTH {
                return Err(ServiceError::internal(
                    "PowerBI compiler structural budget exceeded.",
                ));
            }
            match node {
                Value::Null | Value::Bool(_) => {}
                Value::Number(number) => {
                    let text = number.to_string();
                    if text.contains(['.', 'e', 'E'])
                        && !number.as_f64().is_some_and(f64::is_finite)
                    {
                        return Err(ServiceError::internal(
                            "PowerBI compiler nonfinite number is unsupported.",
                        ));
                    }
                }
                Value::String(text) => self.admit(text)?,
                Value::Array(items) => {
                    for item in items {
                        pending.push((item, depth + 1));
                    }
                }
                Value::Object(map) => {
                    for (key, item) in map {
                        self.admit(key)?;
                        pending.push((item, depth + 1));
                    }
                }
            }
        }
        Ok(())
    }
}

fn attr_text(node: &SourceNode, key: &str) -> String {
    node.attributes
        .get(key)
        .and_then(scalar_text)
        .unwrap_or_default()
}

fn as_page_dim(value: Option<&Value>, fallback: f64) -> f64 {
    let parsed = match value {
        Some(Value::Number(num)) => num.as_f64(),
        Some(Value::String(text)) => parse_float(text),
        Some(Value::Bool(flag)) => Some(if *flag { 1.0 } else { 0.0 }),
        _ => None,
    };
    match parsed {
        Some(val) if val.is_finite() && val > 0.0 => val,
        _ => fallback,
    }
}

fn page_id_of(page: &SourceNode) -> String {
    page.attributes
        .get("page_id")
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty())
        .unwrap_or(&page.name)
        .to_owned()
}

fn load_visual_config(raw: Option<&Map<String, Value>>) -> Map<String, Value> {
    let Some(config) = raw.and_then(|map| map.get("config")) else {
        return Map::new();
    };
    match config {
        Value::String(text) => serde_json::from_str::<Value>(text)
            .ok()
            .and_then(|value| match value {
                Value::Object(map) => Some(map),
                _ => None,
            })
            .unwrap_or_default(),
        Value::Object(map) => map.clone(),
        _ => Map::new(),
    }
}

fn legacy_projections(raw: Option<&Map<String, Value>>) -> Value {
    let config = load_visual_config(raw);
    let Some(single) = config.get("singleVisual").and_then(Value::as_object) else {
        return Value::Null;
    };
    single
        .get("projections")
        .filter(|value| value.is_object())
        .cloned()
        .unwrap_or(Value::Null)
}

fn column_format(node: &SourceNode) -> Option<String> {
    let raw = node.raw_payload.as_ref();
    let properties = raw
        .and_then(|map| map.get("properties"))
        .and_then(Value::as_object);
    let mut value = node
        .attributes
        .get("format_string")
        .filter(|v| truthy(v))
        .or_else(|| raw.and_then(|map| map.get("formatString")));
    if !value.is_some_and(truthy)
        && let Some(props) = properties
    {
        value = props.get("formatString");
    }
    value
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

fn unquoted_name(part: &str) -> String {
    let part = strip(part);
    if part.len() >= 2 && part.starts_with('\'') && part.ends_with('\'') {
        part[1..part.len() - 1].replace("''", "'")
    } else {
        part.to_owned()
    }
}

fn column_sort_by(node: &SourceNode) -> Option<String> {
    let raw = node.raw_payload.as_ref();
    let properties = raw
        .and_then(|map| map.get("properties"))
        .and_then(Value::as_object);
    let mut value = raw.and_then(|map| map.get("sortByColumn"));
    if matches!(value, None | Some(Value::Null))
        && let Some(props) = properties
    {
        value = props.get("sortByColumn");
    }
    let unquoted = unquoted_name(value.and_then(Value::as_str)?);
    (!unquoted.is_empty() && unquoted != node.name).then_some(unquoted)
}

fn split_property_ref(reference: &str) -> (String, String) {
    let trimmed = strip(reference);
    let Some((table, column)) = trimmed.rsplit_once('.') else {
        return (String::new(), String::new());
    };
    (unquoted_name(table), unquoted_name(column))
}

fn pbir_hierarchy_level_key(expression: &Value) -> ServiceResult<Vec<String>> {
    importer::hierarchy_level(expression).map_err(|_| {
        migration::errors::migration_input_error(
            "VISUALS",
            "Unsupported PBIR projection: HierarchyLevel shape",
        )
    })
}

fn query_state_fields(raw: Option<&Map<String, Value>>) -> Vec<&Value> {
    raw.and_then(|raw| raw.get("visual"))
        .and_then(|visual| visual["query"]["queryState"].as_object())
        .into_iter()
        .flat_map(Map::values)
        .flat_map(|bucket| items(bucket, "projections"))
        .filter_map(|item| item.get("field"))
        .collect()
}

fn pbir_hierarchy_columns(
    nodes: &[&SourceNode],
) -> HashMap<(String, String, String), Option<String>> {
    let mut resolved = HashMap::new();
    for table in nodes.iter().filter(|node| node.origin_tag == "table") {
        for hierarchy in table
            .children
            .iter()
            .filter(|child| child.origin_tag == "hierarchy")
        {
            let (Some(levels), Some(columns)) = (
                hierarchy.attributes.get("levels").and_then(Value::as_array),
                hierarchy
                    .attributes
                    .get("level_columns")
                    .and_then(Value::as_array),
            ) else {
                continue;
            };
            if levels.len() != columns.len() {
                continue;
            }
            for (level, column) in levels.iter().zip(columns.iter()) {
                let Some(level_name) = level.as_str() else {
                    continue;
                };
                let key = (
                    table.name.clone(),
                    hierarchy.name.clone(),
                    level_name.to_owned(),
                );
                let target = column
                    .as_str()
                    .filter(|col| !col.is_empty() && !resolved.contains_key(&key))
                    .map(str::to_owned);
                resolved.insert(key, target);
            }
        }
    }
    resolved
}

fn table_children_by_tag<'a>(
    table: &'a SourceNode,
    tags: &[&str],
    name: Option<&str>,
) -> Vec<&'a SourceNode> {
    table
        .children
        .iter()
        .filter(|child| {
            tags.contains(&child.origin_tag.as_str())
                && name.is_none_or(|expected| child.name == expected)
        })
        .collect()
}

fn normalized_ws(text: &str) -> String {
    split_whitespace(text).collect::<Vec<_>>().join(" ")
}

fn pbir_auto_date_levels<'a>(
    nodes: &[&'a SourceNode],
) -> BTreeMap<Vec<String>, Option<(String, String, String)>> {
    let mut tables: HashMap<&str, Vec<&'a SourceNode>> = HashMap::new();
    let mut relationships: HashMap<&str, Vec<&'a SourceNode>> = HashMap::new();
    for node in nodes {
        match node.origin_tag.as_str() {
            "table" => tables.entry(node.name.as_str()).or_default().push(node),
            "relationship" => relationships
                .entry(node.name.as_str())
                .or_default()
                .push(node),
            _ => {}
        }
    }
    let levels = pbir_hierarchy_columns(nodes);
    let only = |list: Option<&Vec<&'a SourceNode>>| -> Option<&'a SourceNode> {
        list.filter(|items| items.len() == 1).map(|items| items[0])
    };
    let resolve = |fact: &str,
                   column: &SourceNode,
                   variation: &Map<String, Value>,
                   hierarchy: &str,
                   level: &str|
     -> Option<(String, String, String)> {
        let rel_name = variation
            .get("relationship")
            .filter(|v| truthy(v))
            .and_then(scalar_text)
            .unwrap_or_default();
        let relationship = only(relationships.get(rel_name.as_str()))?;
        let default = variation.get("default_hierarchy").and_then(Value::as_str)?;
        let (local, default_hierarchy) = split_property_ref(default);
        let attrs = &relationship.attributes;
        let properties = relationship
            .raw_payload
            .as_ref()
            .and_then(|map| map.get("properties"))
            .and_then(Value::as_object)?;
        let targets = attrs.get("to_columns").and_then(Value::as_array)?;
        let from_cols = attrs.get("from_columns").and_then(Value::as_array)?;
        if default_hierarchy != hierarchy
            || attrs.get("from_table").and_then(Value::as_str) != Some(fact)
            || from_cols.len() != 1
            || from_cols[0].as_str() != Some(column.name.as_str())
            || attrs.get("to_table").and_then(Value::as_str) != Some(local.as_str())
            || targets.len() != 1
            || attrs.get("is_active") != Some(&Value::Bool(true))
            || !matches!(
                attrs.get("cross_filter").and_then(Value::as_str),
                Some("single" | "oneDirection")
            )
            || !matches!(
                attrs.get("cardinality").and_then(Value::as_str),
                Some("" | "many_to_one")
            )
            || properties.get("joinOnDateBehavior").and_then(Value::as_str) != Some("datePartOnly")
            || !matches!(
                column
                    .attributes
                    .get("data_type_hint")
                    .and_then(Value::as_str),
                Some("datetime" | "date")
            )
        {
            return None;
        }
        let date = scalar_text(&targets[0])?;
        let local_table = only(tables.get(local.as_str()))?;
        let marks =
            table_children_by_tag(local_table, &["annotation"], Some("__PBI_LocalDateTable"));
        let partitions = table_children_by_tag(local_table, &["partition"], None);
        let dates = table_children_by_tag(local_table, &["column"], Some(&date));
        let quoted = format!("'{}'", fact.replace('\'', "''"));
        let calendar = format!(
            "Calendar(Date(Year(MIN({quoted}[{}])), 1, 1), Date(Year(MAX({quoted}[{}])), 12, 31))",
            column.name, column.name
        );
        if marks.len() != 1
            || py_lower(strip(&attr_text(marks[0], "value"))) != "true"
            || partitions.len() != 1
            || py_lower(&attr_text(partitions[0], "source_kind")) != "calculated"
            || normalized_ws(&attr_text(partitions[0], "source_expression")) != calendar
            || dates.len() != 1
            || dates[0]
                .attributes
                .get("data_type_hint")
                .and_then(Value::as_str)
                != Some("datetime")
        {
            return None;
        }
        let target = levels
            .get(&(local.clone(), hierarchy.to_owned(), level.to_owned()))?
            .as_ref()?;
        if table_children_by_tag(local_table, &["column", "calculated_column"], Some(target)).len()
            != 1
        {
            return None;
        }
        Some((local, target.clone(), date))
    };

    let mut resolved = BTreeMap::new();
    for table in nodes.iter().filter(|node| node.origin_tag == "table") {
        for column in table_children_by_tag(table, &["column", "calculated_column"], None) {
            let Some(variations) = column
                .attributes
                .get("variations")
                .and_then(Value::as_array)
            else {
                continue;
            };
            let mut counts: HashMap<&str, usize> = HashMap::new();
            for item in variations {
                if let Some(name) = item
                    .as_object()
                    .and_then(|v| v.get("name"))
                    .and_then(Value::as_str)
                {
                    *counts.entry(name).or_default() += 1;
                }
            }
            for item in variations {
                let Some(variation) = item.as_object() else {
                    continue;
                };
                let (Some(name), Some(default)) = (
                    variation.get("name").and_then(Value::as_str),
                    variation.get("default_hierarchy").and_then(Value::as_str),
                ) else {
                    continue;
                };
                let (local, hierarchy) = split_property_ref(default);
                for ((owner, candidate, level), target) in &levels {
                    if owner != &local || candidate != &hierarchy || target.is_none() {
                        continue;
                    }
                    let key = vec![
                        table.name.clone(),
                        column.name.clone(),
                        name.to_owned(),
                        hierarchy.clone(),
                        level.clone(),
                    ];
                    let unique =
                        counts.get(name).copied().unwrap_or(0) == 1 && !resolved.contains_key(&key);
                    let value = if unique {
                        resolve(&table.name, column, variation, &hierarchy, level)
                    } else {
                        None
                    };
                    resolved.insert(key, value);
                }
            }
        }
    }
    resolved
}

fn auto_date_part(
    table: &SourceNode,
    name: &str,
    date: &str,
    depth: usize,
) -> Option<&'static str> {
    if depth > 2 {
        return None;
    }
    let matches = table_children_by_tag(table, &["calculated_column"], Some(name));
    if matches.len() != 1 {
        return None;
    }
    let text = normalized_ws(&attr_text(matches[0], "expression"));
    if text == format!("YEAR([{date}])") {
        return Some("year");
    }
    if text == format!("MONTH([{date}])") {
        return Some("month");
    }
    if text == format!("DAY([{date}])") {
        return Some("day");
    }
    if let Some(inner) = text
        .strip_prefix("INT(([")
        .and_then(|s| s.strip_suffix("] + 2) / 3)"))
    {
        return (auto_date_part(table, inner, date, depth + 1) == Some("month"))
            .then_some("quarter");
    }
    if let Some(inner) = text
        .strip_prefix("\"Qtr \" & [")
        .and_then(|s| s.strip_suffix(']'))
    {
        return (auto_date_part(table, inner, date, depth + 1) == Some("quarter"))
            .then_some("quarter_label");
    }
    None
}

fn expr_json(
    kind: &str,
    name: &str,
    entity: &str,
    value: Value,
    data_type: &str,
    op: &str,
    children: Vec<Value>,
) -> Value {
    json!({
        "kind": kind,
        "name": name,
        "entity": entity,
        "value": value,
        "data_type": data_type,
        "op": op,
        "distinct": false,
        "children": children,
    })
}

fn func(name: &str, data_type: &str, source: Value) -> Value {
    expr_json("func", name, "", Value::Null, data_type, "", vec![source])
}

fn auto_date_expression(part: &str, source: Value) -> Value {
    if part != "quarter_label" {
        return func(part, "integer", source);
    }
    let text = |kind: &str, value: Value, op: &str, children: Vec<Value>| {
        expr_json(kind, "", "", value, "string", op, children)
    };
    let quarter = func("quarter", "integer", source.clone());
    let shown = func("to_string", "string", quarter);
    let prefix = text("literal", json!("Qtr "), "", Vec::new());
    let label = text("binary", Value::Null, "concat", vec![prefix, shown]);
    let blank = func("is_blank", "boolean", source);
    let missing = text("literal", Value::Null, "", Vec::new());
    text("conditional", Value::Null, "", vec![blank, missing, label])
}

fn pbix_date_levels(
    nodes: &[&SourceNode],
    semantic_model: &Value,
    referenced: &HashSet<Vec<String>>,
) -> BTreeMap<Vec<String>, (String, String)> {
    let text = |value: &Value| value.as_str().map(str::to_owned);
    let mut asked: BTreeSet<Vec<String>> = referenced
        .iter()
        .filter(|key| key.len() == 5)
        .cloned()
        .collect();
    for node in nodes.iter().filter(|node| node.kind == "visual") {
        let bindings = node
            .raw_payload
            .as_ref()
            .and_then(|raw| raw.get("pbix_bindings"))
            .and_then(Value::as_array);
        for item in bindings.into_iter().flatten() {
            if item["kind"] == "HierarchyLevel" && item["date_table"].is_null() {
                asked.extend(
                    [
                        &item["entity"],
                        &item["variation"][0],
                        &item["variation"][1],
                        &item["hierarchy"],
                        &item["property"],
                    ]
                    .into_iter()
                    .map(text)
                    .collect::<Option<Vec<_>>>(),
                );
            }
        }
    }
    if asked.is_empty() {
        return BTreeMap::new();
    }
    let columns = pbir_hierarchy_columns(nodes);
    let links = linked_calendars(semantic_model);
    asked
        .into_iter()
        .filter_map(|key| {
            let table = links
                .iter()
                .find(|link| link[0] == key[0].as_str() && link[1] == key[1].as_str())?[2]
                .as_str()?
                .to_owned();
            let column = columns
                .get(&(table.clone(), key[3].clone(), key[4].clone()))?
                .clone()?;
            Some((key, (table, column)))
        })
        .collect()
}

fn share_metric(item: &Value, semantic_model: &Value) -> Option<Value> {
    let (owner, name) = (item["entity"].as_str()?, item["property"].as_str()?);
    let find = |list: &Value, name: &str| -> Option<Value> {
        let found = list.as_array()?.iter().find(|entry| entry["name"] == name);
        found.cloned()
    };
    let aggregation = item["aggregation"].as_str();
    let (part, label) = match aggregation {
        None => {
            find(&semantic_model["metrics"], name).filter(|metric| metric["entity"] == owner)?;
            let part = expr_json("measure_ref", name, "", Value::Null, "unknown", "", vec![]);
            (part, format!("%GT {name}"))
        }
        Some(operation) => {
            let field = find(&find(&semantic_model["entities"], owner)?["fields"], name)?;
            let kind = field["data_type"].as_str().unwrap_or("unknown");
            let column = expr_json("field_ref", name, owner, Value::Null, kind, "", vec![]);
            let part = expr_json(
                "agg",
                operation,
                "",
                Value::Null,
                "unknown",
                "",
                vec![column],
            );
            let label = if operation == "sum" {
                format!("%GT {name}")
            } else {
                format!("%GT {} {name}", operation.replace('_', " "))
            };
            (part, label)
        }
    };
    let whole = expr_json(
        "modify",
        "all_selected",
        "",
        Value::Null,
        "unknown",
        "",
        vec![part.clone()],
    );
    let mut metric = json!({
        "name": "",
        "entity": owner,
        "data_type": "decimal",
        "description": "",
        "format_string": "0.00%",
        "hidden": true,
        "expression": expr_json("binary", "", "", Value::Null, "unknown", "div", vec![part, whole]),
    });
    let entities = semantic_model["entities"].as_array()?;
    let qualified = format!("{label} ({owner})");
    [label, qualified].into_iter().find_map(|label| {
        metric["name"] = json!(label);
        let taken = entities
            .iter()
            .any(|entity| find(&entity["fields"], &label).is_some());
        let free = find(&semantic_model["metrics"], &label).is_none_or(|known| known == metric);
        (!taken && free).then(|| metric.clone())
    })
}

fn resolve_shares(nodes: &[&SourceNode], semantic_model: &mut Value) -> HashMap<usize, Value> {
    let mut out = HashMap::new();
    for (index, node) in nodes.iter().enumerate() {
        let Some(bindings) = node
            .raw_payload
            .as_ref()
            .filter(|_| node.kind == "visual")
            .and_then(|raw| raw.get("pbix_bindings"))
            .and_then(Value::as_array)
            .filter(|items| items.iter().any(|item| item["kind"] == "Share"))
        else {
            continue;
        };
        let conditional = node.children.iter().any(|child| {
            child
                .raw_payload
                .as_ref()
                .is_some_and(|raw| raw.get("type").is_some_and(|kind| !kind.is_null()))
        });
        if conditional {
            continue;
        }
        let mut bindings = bindings.clone();
        for item in bindings.iter_mut().filter(|item| item["kind"] == "Share") {
            let Some(metric) = share_metric(item, semantic_model) else {
                continue;
            };
            item["kind"] = json!("Measure");
            item["property"] = metric["name"].clone();
            item["aggregation"] = Value::Null;
            if let Some(metrics) = semantic_model["metrics"].as_array_mut()
                && !metrics.contains(&metric)
            {
                metrics.push(metric);
            }
        }
        out.insert(index, Value::Array(bindings));
    }
    out
}

fn resolve_variation_levels(
    nodes: &[&SourceNode],
    semantic_model: &mut Value,
) -> ServiceResult<BTreeMap<Vec<String>, (String, String)>> {
    let mut referenced = HashSet::new();
    for node in nodes.iter().filter(|node| node.kind == "visual") {
        for field in query_state_fields(node.raw_payload.as_ref()) {
            if let Some(level) = field.as_object().and_then(|map| map.get("HierarchyLevel")) {
                referenced.insert(pbir_hierarchy_level_key(level)?);
            }
        }
    }
    let mut tables: HashMap<&str, Vec<&SourceNode>> = HashMap::new();
    for node in nodes.iter().filter(|node| node.origin_tag == "table") {
        tables.entry(node.name.as_str()).or_default().push(node);
    }
    let mut fields: HashMap<(String, String), Value> = HashMap::new();
    for entity in items(semantic_model, "entities") {
        let Some(entity_name) = entity["name"].as_str() else {
            continue;
        };
        for field in items(entity, "fields") {
            if let Some(field_name) = field["name"].as_str() {
                fields.insert(
                    (entity_name.to_owned(), field_name.to_owned()),
                    field.clone(),
                );
            }
        }
    }
    let mut targets = pbix_date_levels(nodes, semantic_model, &referenced);
    let mut derived: HashMap<String, Vec<Value>> = HashMap::new();
    for (key, resolved) in pbir_auto_date_levels(nodes) {
        let Some((local, target, date)) = resolved else {
            continue;
        };
        targets.insert(key.clone(), (local.clone(), target.clone()));
        if !referenced.contains(&key) {
            continue;
        }
        let Some(local_table) = tables
            .get(local.as_str())
            .filter(|list| list.len() == 1)
            .map(|list| list[0])
        else {
            continue;
        };
        let (fact, column, level) = (key[0].clone(), key[1].clone(), key[4].clone());
        let Some(part) = auto_date_part(local_table, &target, &date, 0) else {
            continue;
        };
        let Some(source) = fields.get(&(fact.clone(), column.clone())) else {
            continue;
        };
        let Some(declared) = fields.get(&(local.clone(), target.clone())) else {
            continue;
        };
        let expected = if part == "quarter_label" {
            "string"
        } else {
            "integer"
        };
        if declared.get("data_type").and_then(Value::as_str) != Some(expected) {
            continue;
        }
        let source_type = source
            .get("data_type")
            .and_then(Value::as_str)
            .unwrap_or("unknown");
        let name = format!("{column} {level}");
        let field = json!({
            "name": name,
            "data_type": expected,
            "is_key": false,
            "nullable": true,
            "hidden": true,
            "description": format!("Power BI auto-date level {local}.{target}"),
            "source_column": "",
            "expression": auto_date_expression(
                part,
                expr_json("field_ref", &column, &fact, Value::Null, source_type, "", Vec::new()),
            ),
        });
        let field_key = (fact.clone(), name);
        let matches = match fields.get(&field_key) {
            None => {
                fields.insert(field_key, field.clone());
                derived.entry(fact.clone()).or_default().push(field);
                true
            }
            Some(existing) => *existing == field,
        };
        if matches {
            targets.insert(key, (fact, format!("{column} {level}")));
        }
    }
    if !derived.is_empty()
        && let Some(entities) = semantic_model
            .get_mut("entities")
            .and_then(Value::as_array_mut)
    {
        for entity in entities {
            let Some(entity_name) = entity
                .get("name")
                .and_then(Value::as_str)
                .map(str::to_owned)
            else {
                continue;
            };
            if let Some(extra) = derived.remove(&entity_name)
                && let Some(entity_fields) = entity.get_mut("fields").and_then(Value::as_array_mut)
            {
                entity_fields.extend(extra);
            }
        }
    }
    Ok(targets)
}

fn text_field<'a>(value: &'a Value, key: &str) -> &'a str {
    value.get(key).and_then(Value::as_str).unwrap_or("")
}

fn flatten_expression(
    expr: &Value,
    arena: &mut Vec<Value>,
    tables: &mut TextTables,
) -> ServiceResult<usize> {
    if !expr.is_object() {
        return Err(ServiceError::internal(
            "PowerBI compiler expression must be an object.",
        ));
    }
    let position = arena.len();
    if position > MAX_EXPRESSION_NODES {
        return Err(ServiceError::internal(
            "PowerBI compiler expression budget exceeded.",
        ));
    }
    let (name, entity) = (text_field(expr, "name"), text_field(expr, "entity"));
    tables.admit(name)?;
    tables.admit(entity)?;
    arena.push(json!([text_field(expr, "kind"), name, entity, []]));
    let children = items(expr, "children")
        .iter()
        .map(|child| flatten_expression(child, arena, tables))
        .collect::<ServiceResult<Vec<_>>>()?;
    arena[position][3] = json!(children);
    Ok(position)
}

fn build_model_request(model: &Value, tables: &mut TextTables) -> ServiceResult<Value> {
    if !items(model, "filters").is_empty() {
        return Err(migration::errors::migration_input_error(
            "FILTERS",
            "PowerBI compiler semantic filters are unsupported.",
        ));
    }
    let name = text_field(model, "name");
    let schema_version = text_field(model, "schema_version");
    tables.admit(name)?;
    tables.admit(schema_version)?;
    let mut arena = Vec::new();
    let mut entities = Vec::new();
    for entity in items(model, "entities") {
        let entity_name = text_field(entity, "name");
        tables.admit(entity_name)?;
        let mut fields = Vec::new();
        for field in items(entity, "fields") {
            let field_name = text_field(field, "name");
            tables.admit(field_name)?;
            let expr = match field.get("expression") {
                None | Some(Value::Null) => Value::Null,
                Some(expr) => Value::from(flatten_expression(expr, &mut arena, tables)?),
            };
            fields.push(json!({
                "name": field_name,
                "expr": expr,
            }));
        }
        entities.push(json!({
            "name": entity_name,
            "fields": fields,
        }));
    }
    let mut metrics = Vec::new();
    for metric in items(model, "metrics") {
        let metric_name = text_field(metric, "name");
        let entity = text_field(metric, "entity");
        let format_string = text_field(metric, "format_string");
        tables.admit(metric_name)?;
        tables.admit(entity)?;
        tables.admit(format_string)?;
        let expr = metric
            .get("expression")
            .filter(|v| !v.is_null())
            .ok_or_else(|| {
                ServiceError::internal("PowerBI compiler metric expression is missing.")
            })?;
        let expr_index = flatten_expression(expr, &mut arena, tables)?;
        metrics.push(json!({
            "name": metric_name,
            "entity": entity,
            "format_string": format_string,
            "expr": expr_index,
        }));
    }
    let mut parameters = Vec::new();
    for param in items(model, "parameters") {
        let param_name = text_field(param, "name");
        tables.admit(param_name)?;
        parameters.push(Value::String(param_name.to_owned()));
    }
    let relationships = items(model, "relationships").len();
    let lookups = direct_lookups(model);
    let reach = filter_reach(model);
    for entity_name in reach.keys() {
        tables.admit(entity_name)?;
    }
    let mut request = json!({
        "name": name,
        "schema_version": schema_version,
        "relationships": relationships,
        "lookups": lookups,
        "filter_reach": reach,
        "unique_keys": unique_keys(model),
        "row_links": row_links(model),
        "entities": entities,
        "metrics": metrics,
        "parameters": parameters,
        "nodes": arena,
    });
    if let Some(related) = related_lookups(model) {
        request["related_lookups"] = related;
    }
    if let Some(spread) = spread_lookups(model) {
        request["spread_lookups"] = spread;
    }
    if let Some(bridged) = bridged_lookups(model) {
        request["bridged_lookups"] = bridged;
    }
    Ok(request)
}

fn build_nodes_request(
    nodes: &[&SourceNode],
    shares: &HashMap<usize, Value>,
    tables: &mut TextTables,
    counter: &mut usize,
) -> ServiceResult<Vec<Value>> {
    let positions: HashMap<*const SourceNode, usize> = nodes
        .iter()
        .enumerate()
        .map(|(index, node)| (std::ptr::from_ref(*node), index))
        .collect();
    let mut page_visuals = HashSet::new();
    let mut table_columns = HashSet::new();
    for node in nodes {
        if node.kind == "page" && node.origin_tag == "page" {
            for child in node.children.iter().filter(|child| child.kind == "visual") {
                if let Some(&idx) = positions.get(&std::ptr::from_ref(child)) {
                    page_visuals.insert(idx);
                }
            }
        }
        if node.origin_tag == "table" {
            for child in &node.children {
                if let Some(&idx) = positions.get(&std::ptr::from_ref(child)) {
                    table_columns.insert(idx);
                }
            }
        }
    }
    let mut out = Vec::with_capacity(nodes.len());
    for (index, node) in nodes.iter().enumerate() {
        let mut attrs = Map::new();
        let mut raw = Value::Null;
        if node.kind == "page" && node.origin_tag == "page" {
            let page_id = page_id_of(node);
            tables.admit(&page_id)?;
            attrs.insert("page_id".to_owned(), Value::String(page_id));
            attrs.insert(
                "width".to_owned(),
                json!(as_page_dim(node.attributes.get("width"), 1280.0)),
            );
            attrs.insert(
                "height".to_owned(),
                json!(as_page_dim(node.attributes.get("height"), 720.0)),
            );
            if let Some(payload) = node.raw_payload.as_ref() {
                raw = Value::Object(payload.clone());
                tables.admit_json(&raw, counter)?;
            }
        } else if node.kind == "visual" && page_visuals.contains(&index) {
            let visual_type = node
                .attributes
                .get("visual_type")
                .and_then(Value::as_str)
                .unwrap_or("");
            let visual_id = match node.attributes.get("visual_id") {
                Some(value) => scalar_text(value).unwrap_or_else(|| node.name.clone()),
                None => node.name.clone(),
            };
            let projections = legacy_projections(node.raw_payload.as_ref());
            tables.admit(visual_type)?;
            tables.admit(&visual_id)?;
            tables.admit_json(&projections, counter)?;
            attrs.insert(
                "visual_type".to_owned(),
                Value::String(visual_type.to_owned()),
            );
            attrs.insert("visual_id".to_owned(), Value::String(visual_id));
            attrs.insert("projections".to_owned(), projections);
            if let Some(payload) = node.raw_payload.as_ref() {
                let mut stripped = Map::new();
                for (key, value) in payload {
                    if key != "config" {
                        stripped.insert(key.clone(), value.clone());
                    }
                }
                if let Some(bindings) = shares.get(&index) {
                    stripped.insert("pbix_bindings".to_owned(), bindings.clone());
                }
                raw = Value::Object(stripped);
                tables.admit_json(&raw, counter)?;
            }
        } else if node.kind == "filter" {
            if let Some(payload) = node.raw_payload.as_ref() {
                raw = Value::Object(payload.clone());
                tables.admit_json(&raw, counter)?;
            }
        } else if matches!(
            node.origin_tag.as_str(),
            "report" | "report_layout" | "report_config"
        ) {
            if let Some(theme) = node.raw_payload.as_ref().and_then(|p| p.get("pbix_theme")) {
                raw = json!({"pbix_theme": theme});
                tables.admit_json(&raw, counter)?;
            } else if node.origin_tag == "report_config"
                && let Some(base_name) = node
                    .raw_payload
                    .as_ref()
                    .and_then(|p| p.get("themeCollection"))
                    .and_then(|t| t.get("baseTheme"))
                    .and_then(|b| b.get("name"))
                    .and_then(Value::as_str)
                    .filter(|s| s.len() <= 128 && s.starts_with("Fluent2-"))
            {
                raw = json!({"pbix_theme": {"base_name": base_name}});
                tables.admit_json(&raw, counter)?;
            }
        } else if node.origin_tag == "hierarchy" && table_columns.contains(&index) {
            if let (Some(levels), Some(columns)) = (
                node.attributes.get("levels").and_then(Value::as_array),
                node.attributes
                    .get("level_columns")
                    .and_then(Value::as_array),
            ) && levels.len() == columns.len()
            {
                let mut pairs = Vec::with_capacity(levels.len());
                for (level, column) in levels.iter().zip(columns.iter()) {
                    let Some(level_name) = level.as_str() else {
                        continue;
                    };
                    tables.admit(level_name)?;
                    let col_value = match column.as_str().filter(|col| !col.is_empty()) {
                        Some(col) => {
                            tables.admit(col)?;
                            Value::String(col.to_owned())
                        }
                        None => Value::Null,
                    };
                    pairs.push(json!([level_name, col_value]));
                }
                attrs.insert("level_columns".to_owned(), Value::Array(pairs));
            }
        } else if matches!(node.origin_tag.as_str(), "column" | "calculated_column")
            && table_columns.contains(&index)
        {
            let format = column_format(node);
            let sort_by = column_sort_by(node);
            if let Some(value) = &format {
                tables.admit(value)?;
            }
            if let Some(value) = &sort_by {
                tables.admit(value)?;
            }
            attrs.insert(
                "format".to_owned(),
                format.map_or(Value::Null, Value::String),
            );
            attrs.insert(
                "sort_by".to_owned(),
                sort_by.map_or(Value::Null, Value::String),
            );
        }
        tables.admit(&node.origin_tag)?;
        tables.admit(&node.name)?;
        tables.admit(&node.node_id)?;
        let mut children = Vec::with_capacity(node.children.len());
        for child in &node.children {
            let child_idx = *positions
                .get(&std::ptr::from_ref(child))
                .ok_or_else(|| ServiceError::internal("PowerBI compiler node index missing."))?;
            children.push(child_idx);
        }
        out.push(json!({
            "k": node.kind,
            "t": node.origin_tag,
            "n": node.name,
            "i": node.node_id,
            "a": attrs,
            "r": raw,
            "c": children,
        }));
    }
    Ok(out)
}

fn omitted_column_notes(source_ast: &SourceAst) -> Vec<String> {
    source_ast
        .metadata
        .get("omitted_columns")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|column| {
            let part = |key: &str| column.get(key).and_then(Value::as_str);
            let cause = match part("data_type")? {
                "unavailable" => "its calculation has an error in Power BI".to_owned(),
                kind => format!("{kind} data is not supported"),
            };
            Some(format!(
                "column {}.{}: {cause}, so visuals that use it show no data",
                part("table")?,
                part("name")?,
            ))
        })
        .collect()
}

fn build_compile_request(
    source_ast: &SourceAst,
    nodes: &[&SourceNode],
    semantic_model: &mut Value,
    notes: &[String],
) -> ServiceResult<Value> {
    if source_ast.origin_kind != POWER_BI {
        return Err(migration::errors::invalid_migration_input(
            "PowerBiRenderPlanCompiler expects a power_bi SourceAST.",
        ));
    }
    if nodes.len() > MAX_COMPILER_NODES {
        return Err(ServiceError::internal(
            "PowerBI compiler node budget exceeded.",
        ));
    }
    let mut tables = TextTables::default();
    let mut counter = 0usize;
    tables.admit(COMPILER_DESTINATION)?;
    tables.admit(&source_ast.root.name)?;
    let provenance = source_ast.provenance.as_ref();
    let artifact_path = provenance.map_or("", |p| p.artifact_path.as_str());
    let artifact_hash = provenance.map_or("", |p| p.artifact_hash.as_str());
    tables.admit(&source_ast.origin_kind)?;
    tables.admit(artifact_path)?;
    tables.admit(artifact_hash)?;
    tables.admit(SOURCE_AST_SCHEMA_VERSION)?;
    let targets = resolve_variation_levels(nodes, semantic_model)?;
    let shares = resolve_shares(nodes, semantic_model);
    let model = build_model_request(semantic_model, &mut tables)?;
    let mut semantic_notes = Vec::with_capacity(notes.len());
    for note in notes {
        tables.admit(note)?;
        semantic_notes.push(Value::String(note.clone()));
    }
    let encoded_nodes = build_nodes_request(nodes, &shares, &mut tables, &mut counter)?;
    let mut variation_levels = Vec::with_capacity(targets.len());
    for (key, (entity, field)) in targets {
        if key.len() != 5 {
            continue;
        }
        let mut entry = Vec::with_capacity(7);
        for part in key.into_iter().chain([entity, field]) {
            tables.admit(&part)?;
            entry.push(Value::String(part));
        }
        variation_levels.push(Value::Array(entry));
    }
    Ok(json!({
        "protocol": compiler::PROTOCOL,
        "destination": COMPILER_DESTINATION,
        "origin": POWER_BI,
        "doc_name": source_ast.root.name,
        "source": {
            "origin": source_ast.origin_kind,
            "artifact_path": artifact_path,
            "artifact_hash": artifact_hash,
            "source_ast_schema_version": SOURCE_AST_SCHEMA_VERSION,
        },
        "model": model,
        "semantic_notes": semantic_notes,
        "nodes": encoded_nodes,
        "variation_levels": variation_levels,
        "fold": tables.fold,
        "lower": tables.lower,
        "escapes": tables.escapes,
    }))
}

fn splice_raw_filters(body: &mut Value, nodes: &[&SourceNode]) -> ServiceResult<()> {
    let malformed =
        || ServiceError::internal("PowerBI compiler preserved-filter section is malformed.");
    let entries = body
        .get_mut("metadata")
        .and_then(|metadata| metadata.get_mut("raw_filters_preserved"))
        .and_then(Value::as_array_mut)
        .ok_or_else(malformed)?;
    for entry in entries {
        let map = entry.as_object_mut().ok_or_else(malformed)?;
        let raw = map
            .shift_remove("raw_node")
            .and_then(|index| usize::try_from(index.as_u64()?).ok())
            .and_then(|index| nodes.get(index))
            .filter(|node| node.kind == "filter")
            .and_then(|node| node.raw_payload.clone())
            .ok_or_else(malformed)?;
        map.insert("raw".to_owned(), Value::Object(raw));
    }
    Ok(())
}

fn unpack_compile_response(
    mut response: Value,
    semantic_model: Value,
    semantic_notes: &[String],
    nodes: &[&SourceNode],
) -> ServiceResult<PowerBiCompilation> {
    let Some(map) = response.as_object_mut() else {
        return Err(ServiceError::internal(
            "PowerBI compiler response shape is invalid.",
        ));
    };
    let notes_value = map
        .shift_remove("notes")
        .ok_or_else(|| ServiceError::internal("PowerBI compiler response missing notes."))?;
    let compiled_notes = serde_json::from_value::<Vec<String>>(notes_value.clone())
        .map_err(ServiceError::internal)?;
    if !compiled_notes.starts_with(semantic_notes) {
        return Err(ServiceError::internal(
            "PowerBI compiler notes disagree with the semantic notes.",
        ));
    }
    let presentation_ir = map
        .shift_remove("presentation")
        .filter(Value::is_object)
        .ok_or_else(|| ServiceError::internal("PowerBI compiler response missing presentation."))?;
    let interaction_ir = map
        .shift_remove("interaction")
        .filter(Value::is_object)
        .ok_or_else(|| ServiceError::internal("PowerBI compiler response missing interaction."))?;
    let mut body = map
        .shift_remove("body")
        .filter(Value::is_object)
        .ok_or_else(|| ServiceError::internal("PowerBI compiler response missing body."))?;
    splice_raw_filters(&mut body, nodes)?;
    if body
        .get("metadata")
        .and_then(|metadata| metadata.get("diagnostics"))
        != Some(&notes_value)
    {
        return Err(ServiceError::internal(
            "PowerBI compiler diagnostics disagree with the notes.",
        ));
    }
    let announced: Vec<(&str, &str, &str)> = items(&presentation_ir, "pages")
        .iter()
        .flat_map(|page| {
            let page_id = text_field(page, "page_id");
            items(page, "visuals")
                .iter()
                .filter(|visual| {
                    visual["is_visible"] != false
                        || visual["intent"] == "slicer_filter"
                        || visual["properties"]["shown_by_action"] == true
                })
                .map(move |visual| {
                    (
                        text_field(visual, "visual_id"),
                        page_id,
                        text_field(visual, "title"),
                    )
                })
        })
        .collect();
    let declared: Vec<(&str, &str, &str)> = items(&body, "visuals")
        .iter()
        .map(|visual| {
            (
                text_field(visual, "name"),
                text_field(visual, "page"),
                text_field(visual, "title"),
            )
        })
        .collect();
    if announced != declared {
        return Err(ServiceError::internal(
            "PowerBI compiler render plan disagrees with the presentation.",
        ));
    }
    Ok(PowerBiCompilation {
        semantic_model,
        presentation_ir,
        interaction_ir,
        render_plan: body,
        notes: compiled_notes,
    })
}

#[async_trait]
impl PowerBiRenderPlanCompiler for Native {
    async fn compile_native(
        &self,
        source_ast: &SourceAst,
        mut semantic_model: Value,
        notes: Vec<String>,
    ) -> ServiceResult<PowerBiCompilation> {
        let ast = source_ast.clone();
        blocking(move || {
            let mut all_notes = omitted_column_notes(&ast);
            all_notes.extend(notes);
            let notes = all_notes;
            let nodes = ast.root.walk();
            let request = build_compile_request(&ast, &nodes, &mut semantic_model, &notes)?;
            let response = invoke(request, compiler::run)?;
            unpack_compile_response(response, semantic_model, &notes, &nodes)
        })
        .await
    }
}

#[cfg(test)]
mod tests {
    use std::fs::File;

    use super::*;

    #[test]
    fn power_bi_summary_uses_only_schema() {
        let dataset = MaterializedDataset {
            name: "orders".into(),
            parquet_path: Default::default(),
            row_count: 1_000_000,
            schema: vec![migration::dataset::DatasetColumn {
                name: "city".into(),
                data_type: "string".into(),
                nullable: false,
            }],
            aliases: BTreeMap::new(),
            omitted_columns: Vec::new(),
        };
        let summary = export_dataset(&dataset, PbipData::Summary).unwrap();
        assert_eq!(summary.columns, ["city"]);
        assert!(summary.rows.is_empty());
    }

    fn sample_model() -> Value {
        json!({
            "schema_version": "2.0.0",
            "name": "SalesModel",
            "entities": [
                {
                    "name": "Sales",
                    "fields": [
                        {"name": "Region", "data_type": "string", "expression": null},
                        {
                            "name": "Amount",
                            "data_type": "decimal",
                            "expression": {
                                "kind": "literal",
                                "name": "1",
                                "entity": "",
                                "value": 1,
                                "data_type": "decimal",
                                "op": "",
                                "distinct": false,
                                "children": []
                            }
                        }
                    ]
                },
                {
                    "name": "Calendar",
                    "fields": [
                        {"name": "Month", "data_type": "string", "expression": null},
                        {"name": "MonthNum", "data_type": "integer", "expression": null}
                    ]
                }
            ],
            "relationships": [
                {
                    "name": "r1",
                    "from_entity": "Sales",
                    "from_fields": ["Date"],
                    "to_entity": "Calendar",
                    "to_fields": ["Date"],
                    "cardinality": "many_to_one",
                    "cross_filter": "single",
                    "active": true
                }
            ],
            "metrics": [
                {
                    "name": "Total",
                    "entity": "Sales",
                    "format_string": "$#,##0",
                    "expression": {
                        "kind": "agg",
                        "name": "sum",
                        "entity": "",
                        "value": null,
                        "data_type": "decimal",
                        "op": "",
                        "distinct": false,
                        "children": [
                            {
                                "kind": "field_ref",
                                "name": "Amount",
                                "entity": "Sales",
                                "value": null,
                                "data_type": "decimal",
                                "op": "",
                                "distinct": false,
                                "children": []
                            }
                        ]
                    }
                }
            ],
            "parameters": [
                {"name": "TopN", "data_type": "integer"}
            ],
            "filters": [],
            "rls_intents": [],
            "description": ""
        })
    }

    fn object(value: Value) -> Map<String, Value> {
        value.as_object().unwrap().clone()
    }

    fn sample_ast() -> SourceAst {
        let mut root = SourceNode::power_bi("sn_root".into(), "document", "pbip", "SalesDoc");
        let mut table = SourceNode::power_bi("sn_table".into(), "datasource", "table", "Calendar");
        let mut month = SourceNode::power_bi("sn_month".into(), "field", "column", "Month");
        month.raw_payload = Some(
            json!({"formatString": "MMM", "sortByColumn": "'MonthNum'"})
                .as_object()
                .unwrap()
                .clone(),
        );
        let mut hierarchy =
            SourceNode::power_bi("sn_hier".into(), "field", "hierarchy", "DateHierarchy");
        hierarchy
            .attributes
            .insert("levels".into(), json!(["Year", "Month"]));
        hierarchy
            .attributes
            .insert("level_columns".into(), json!(["Year", ""]));
        table.children = vec![month, hierarchy];

        let mut page = SourceNode::power_bi("sn_page".into(), "page", "page", "Overview");
        page.attributes.insert("page_id".into(), json!("p1"));
        let mut visual = SourceNode::power_bi("sn_vis".into(), "visual", "visual", "Revenue");
        visual
            .attributes
            .insert("visual_type".into(), json!("barChart"));
        visual.attributes.insert("visual_id".into(), json!("v1"));
        visual.raw_payload = Some(
            json!({
                "config": serde_json::to_string(&json!({
                    "singleVisual": {
                        "projections": {
                            "Category": [{"queryRef": "Sales.Region"}],
                            "Y": [{"queryRef": "Sales.Total"}]
                        }
                    }
                }))
                .unwrap(),
                "position": {"x": 10, "y": 20, "width": 300, "height": 200}
            })
            .as_object()
            .unwrap()
            .clone(),
        );
        let mut filter = SourceNode::power_bi("sn_flt".into(), "filter", "filter", "RegionFilter");
        filter.raw_payload = Some(
            json!({
                "displayName": "Straße\nFilter",
                "field": {"Column": {"Expression": {"SourceRef": {"Entity": "Sales"}}, "Property": "Region"}},
                "filter": {
                    "From": [{"Name": "s", "Entity": "Sales", "Type": 0}],
                    "Where": [{"Condition": {"In": {"Expressions": [{"Column": {"Expression": {"SourceRef": {"Source": "s"}}, "Property": "Region"}}], "Values": [[{"Literal": {"Value": "'East'"}}]]}}}]
                }
            })
            .as_object()
            .unwrap()
            .clone(),
        );
        visual.children = vec![filter];
        page.children = vec![visual];
        root.children = vec![table, page];
        SourceAst {
            origin_kind: POWER_BI.into(),
            root,
            provenance: None,
            metadata: Map::new(),
        }
    }

    #[test]
    fn compile_request_matches_wire_protocol_and_roundtrips_through_compiler() {
        let ast = sample_ast();
        let nodes = ast.root.walk();
        let mut model = sample_model();
        let notes = vec!["note-1".to_owned()];
        let request = build_compile_request(&ast, &nodes, &mut model, &notes).unwrap();

        assert_eq!(request["destination"], "dataviz_render");
        assert_eq!(request["model"]["relationships"], 1);
        assert_eq!(request["model"]["lookups"], json!({"Sales": ["Calendar"]}));
        assert_eq!(
            request["model"]["filter_reach"],
            json!({"Calendar": [], "Sales": ["Calendar"]})
        );
        assert_eq!(
            request["model"]["row_links"],
            json!([["Sales", "Date", "Calendar", "Date"]])
        );
        assert_eq!(request["model"]["parameters"], json!(["TopN"]));
        assert_eq!(request["model"]["nodes"].as_array().unwrap().len(), 3);
        assert_eq!(request["model"]["metrics"][0]["expr"], 1);
        assert_eq!(request["model"]["nodes"][1][3], json!([2]));

        assert_eq!(request["fold"]["ß"], "ss");
        assert_eq!(request["lower"]["ß"], "ß");
        assert_eq!(request["escapes"]["\n"], "\\n");

        let encoded = request["nodes"].as_array().unwrap();
        let page_node = encoded.iter().find(|n| n["i"] == "sn_page").unwrap();
        assert_eq!(
            page_node["a"],
            json!({"page_id": "p1", "width": 1280.0, "height": 720.0})
        );
        let vis_node = encoded.iter().find(|n| n["i"] == "sn_vis").unwrap();
        assert!(vis_node["r"].is_object());
        assert!(vis_node["r"].get("config").is_none());
        assert_eq!(
            vis_node["a"]["projections"],
            json!({
                "Category": [{"queryRef": "Sales.Region"}],
                "Y": [{"queryRef": "Sales.Total"}]
            })
        );
        let col_node = encoded.iter().find(|n| n["i"] == "sn_month").unwrap();
        assert_eq!(
            col_node["a"],
            json!({"format": "MMM", "sort_by": "MonthNum"})
        );
        let hier_node = encoded.iter().find(|n| n["i"] == "sn_hier").unwrap();
        assert_eq!(
            hier_node["a"],
            json!({"level_columns": [["Year", "Year"], ["Month", null]]})
        );

        let response = invoke(request, compiler::run).unwrap();
        let compiled = unpack_compile_response(response, model, &notes, &nodes).unwrap();
        assert_eq!(compiled.notes[0], "note-1");
        assert_eq!(
            compiled.presentation_ir["metadata"]["pbi_backgrounds"],
            true
        );
        assert!(compiled.presentation_ir.get("pages").is_some());
        assert!(compiled.interaction_ir.get("pages").is_some());
        assert!(compiled.render_plan.get("visuals").is_some());
        assert!(compiled.render_plan.get("body").is_none());
        let preserved = compiled.render_plan["metadata"]["raw_filters_preserved"]
            .as_array()
            .unwrap();
        assert_eq!(preserved.len(), 1);
        assert!(preserved[0].get("raw_node").is_none());
        assert_eq!(preserved[0]["raw"]["displayName"], "Straße\nFilter");
        assert_eq!(
            compiled.render_plan["metadata"]["diagnostics"],
            json!(compiled.notes)
        );
    }

    fn imported_template(members: &[(&str, Value)]) -> ServiceResult<SourceAst> {
        use std::io::Write;
        let workspace = tempfile::tempdir().unwrap();
        let source = workspace.path().join("source.pbit");
        let mut zip = zip::ZipWriter::new(File::create(&source).unwrap());
        for (name, body) in members {
            zip.start_file(*name, zip::write::SimpleFileOptions::default())
                .unwrap();
            zip.write_all(body.to_string().as_bytes()).unwrap();
        }
        zip.finish().unwrap();
        migration::pbit::import_pbit(
            &super::super::archive::Archives::default(),
            &Native,
            &source,
            workspace.path(),
            ArchiveLimits {
                max_files: 10,
                max_expanded_bytes: 65_536,
            },
        )
    }

    fn synthetic_project() -> std::path::PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../pbir-importer/tests/fixtures/pbi_import/synthetic_sales")
    }

    fn imported_project(project: &Path) -> ServiceResult<SourceAst> {
        migration::pbip::import_pbip(
            &Native,
            &Native,
            &project.join("SyntheticSales.pbip"),
            project,
            project,
            ArchiveLimits {
                max_files: 100,
                max_expanded_bytes: 1 << 20,
            },
        )
    }

    fn written_project(files: &[(&str, Value)]) -> tempfile::TempDir {
        let project = tempfile::tempdir().unwrap();
        let manifest = ("SyntheticSales.pbip", json!({}));
        for (name, content) in files.iter().chain([&manifest]) {
            let path = project.path().join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            let text = match content {
                Value::String(text) => text.clone(),
                content => content.to_string(),
            };
            std::fs::write(path, text).unwrap();
        }
        project
    }

    #[test]
    fn a_project_inlines_a_selected_tmdl_calculation_item() {
        let project = written_project(&[
            (
                "Sales.SemanticModel/definition/tables/Sales.tmdl",
                json!(
                    "table Sales\n\tmeasure Total = 1\n\tmeasure Prior = CALCULATE([Total], 'Time'[Period] = \"Previous\")\n"
                ),
            ),
            (
                "Sales.SemanticModel/definition/tables/Time.tmdl",
                json!(
                    "table Time\n\tcalculationGroup\n\t\tcalculationItem Previous = SELECTEDMEASURE() - 1\n\tcolumn Period\n\t\tsourceColumn: Name\n\tpartition Time = calculationGroup\n"
                ),
            ),
        ]);
        let ast = imported_project(project.path()).unwrap();
        assert_eq!(ast.metadata["calculation_groups"], json!(["Time"]));
        let prior = ast
            .root
            .walk()
            .into_iter()
            .find(|node| node.name == "Prior")
            .unwrap();
        assert_eq!(prior.attributes["expression"], "[Total] - 1");
    }

    #[tokio::test]
    async fn a_column_selects_only_one_matching_calculation_item() {
        use dataviz_service_migration::ports::{HydrationLimits, PowerBiDatasetHydrator};
        let project = written_project(&[(
            "Sales.Dataset/model.bim",
            json!({"model":{"tables":[
                {"name":"Choices","columns":[{"name":"Label","type":"calculatedTableColumn","dataType":"string","sourceColumn":"[Value]"}],
                 "partitions":[{"mode":"import","source":{"type":"calculated","expression":"{\"Prior\",\"Now\",\"Other\"}"}}],
                 "measures":[{"name":"Base","expression":"10"},{"name":"Result","expression":"CALCULATE([Base], TREATAS(DISTINCT(Choices[Label]), Shift[Item]))"}]},
                {"name":"Shift","columns":[{"name":"Item","sourceColumn":"Name","dataType":"string"}],
                 "calculationGroup":{"calculationItems":[{"name":"Prior","expression":"SELECTEDMEASURE() - 1"},{"name":"Now","expression":"20"}]}}
            ]}}),
        )]);
        let mut ast = imported_project(project.path()).unwrap();
        let output = tempfile::tempdir().unwrap();
        let hydrated = super::super::hydration::PowerQuery::new()
            .hydrate_powerbi_datasets(&ast, &HydrationLimits::default(), output.path())
            .await
            .unwrap();
        migration::powerbi_job::use_stored_calculations(&mut ast, &hydrated.datasets);
        let (model, _) = migration::ir_compiler::compile_powerbi_ast(&ast, &Native).unwrap();
        let tables = crate::local_tables::job_tables(
            &dataviz_service_query::DuckDBLimits::default(),
            &hydrated.datasets,
            None,
        )
        .unwrap();
        for (choices, expected) in [
            (vec!["Prior"], 9),
            (vec!["Now"], 20),
            (vec!["Other"], 10),
            (vec!["Prior", "Other"], 9),
            (vec!["Prior", "Now"], 10),
        ] {
            let query = json!({"from_datasource":"Choices","select":[{"expression":{"kind":"measure_ref","name":"Result"}}],
                "filters":[{"op":"in","expression":{"kind":"field_ref","entity":"Choices","name":"Label"},"values":choices}]});
            let data = tables
                .query(&model, &hydrated.datasets, &query)
                .await
                .unwrap();
            assert_eq!(
                data.rows[0][0].value().unwrap().as_f64(),
                Some(f64::from(expected)),
                "{choices:?}"
            );
        }
    }

    #[tokio::test]
    async fn project_calculated_tables_hydrate_without_a_desktop_cache() {
        use dataviz_service_migration::ports::{HydrationLimits, PowerBiDatasetHydrator};
        let project = written_project(&[(
            "Sales.SemanticModel/definition/tables/Scale.tmdl",
            json!(
                "table Scale\n\tcalculatedTableColumn Id\n\t\tdataType: int64\n\t\tsourceColumn: [Value]\n\tpartition Scale = calculated\n\t\tmode: import\n\t\tsource = GENERATESERIES(1,3)\n"
            ),
        )]);
        let tom = written_project(&[(
            "Sales.Dataset/model.bim",
            json!({"model":{"tables":[{
                "name":"Scale","columns":[{"name":"Id","type":"calculatedTableColumn","dataType":"int64","sourceColumn":"[Value]"}],
                "partitions":[{"mode":"import","source":{"type":"calculated","expression":"GENERATESERIES(1,3)"}}]
            }]}}),
        )]);
        for fixture in [project, tom] {
            let mut ast = imported_project(fixture.path()).unwrap();
            let output = tempfile::tempdir().unwrap();
            let Ok(hydrated) = super::super::hydration::PowerQuery::new()
                .hydrate_powerbi_datasets(&ast, &HydrationLimits::default(), output.path())
                .await
            else {
                panic!("hydration failed")
            };
            assert!(
                hydrated.datasets.contains_key("Scale"),
                "{:?}",
                hydrated.sources
            );
            assert_eq!(hydrated.datasets["Scale"].schema[0].name, "Id");
            migration::powerbi_job::use_stored_calculations(&mut ast, &hydrated.datasets);
            let (model, _) = migration::ir_compiler::compile_powerbi_ast(&ast, &Native).unwrap();
            assert_eq!(model["entities"][0]["fields"][0]["source_column"], "Id");
        }
    }

    #[tokio::test]
    async fn a_project_with_the_older_files_matches_its_template() {
        let schema = json!({"model": {"tables": [
            {"name": "Sales", "columns": [{"name": "Region", "dataType": "string"}],
             "measures": [{"name": "Total", "expression": "1"}]},
            {"name": "Time", "columns": [{"name": "Item", "dataType": "string"}],
             "calculationGroup": {"calculationItems": []}}]}});
        let card = json!({"name": "card", "singleVisual": {"visualType": "card",
            "projections": {"Values": [{"queryRef": "Sales.Total"}]},
            "prototypeQuery": {"From": [{"Name": "s", "Entity": "Sales", "Type": 0}],
                "Select": [{"Name": "Sales.Total", "Measure": {
                    "Expression": {"SourceRef": {"Source": "s"}}, "Property": "Total"}}]}}});
        let layout = json!({"sections": [{"name": "s1", "displayName": "Page",
            "visualContainers": [{"x": 5, "config": card.to_string()}]}]});
        let project = written_project(&[
            ("Sales.Dataset/model.bim", schema.clone()),
            ("Sales.Report/report.json", layout.clone()),
        ]);
        let project = imported_project(project.path()).unwrap();
        let template =
            imported_template(&[("DataModelSchema", schema), ("Report/Layout", layout)]).unwrap();
        assert_eq!(project.metadata["calculation_groups"], json!(["Time"]));
        let compiled = async |ast: &SourceAst| {
            Native
                .compile_native(ast, sample_model(), Vec::new())
                .await
                .unwrap()
        };
        let (project, template) = (compiled(&project).await, compiled(&template).await);
        assert_eq!(
            project.render_plan["visuals"][0]["query"]["select"][0]["expression"]["name"],
            "Total"
        );
        assert_eq!(
            project.render_plan["visuals"],
            template.render_plan["visuals"]
        );
    }

    #[tokio::test]
    async fn an_incomplete_page_list_and_an_unknown_field_only_affect_their_own_visual() {
        let card = |name: &str, field: Value| {
            json!({"name": name,
            "position": {"x": 1, "y": 2, "width": 30, "height": 40},
            "visual": {"visualType": "card", "query": {"queryState": {
                "Values": {"projections": [{"field": field}]}}}}})
        };
        let owner = json!({"SourceRef": {"Entity": "Sales"}});
        let total = json!({"Measure": {"Expression": owner, "Property": "Total"}});
        let level = json!({"HierarchyLevel": {"Level": "Year", "Expression": {"Hierarchy": {
            "Hierarchy": "Lost", "Expression": owner}}}});
        let page =
            |name: &str| json!({"name": name, "displayName": name, "width": 1280, "height": 720});
        let project = written_project(&[
            (
                "Sales.SemanticModel/definition/tables/Sales.tmdl",
                json!("table Sales\n\tcolumn Region\n\t\tdataType: string\n\tmeasure Total = 1\n"),
            ),
            (
                "Sales.Report/definition/pages/pages.json",
                json!({"pageOrder": ["second", "deleted"]}),
            ),
            ("Sales.Report/definition/pages/a/page.json", page("first")),
            ("Sales.Report/definition/pages/b/page.json", page("second")),
            (
                "Sales.Report/definition/pages/b/visuals/x/visual.json",
                card("good", total),
            ),
            (
                "Sales.Report/definition/pages/b/visuals/y/visual.json",
                card("bad", level),
            ),
        ]);
        let compiled = Native
            .compile_native(
                &imported_project(project.path()).unwrap(),
                sample_model(),
                Vec::new(),
            )
            .await
            .unwrap();
        let pages = compiled.presentation_ir["pages"].as_array().unwrap();
        let ids: Vec<_> = pages.iter().map(|page| &page["page_id"]).collect();
        assert_eq!(ids, ["second", "first"]);
        let visuals = compiled.render_plan["visuals"].as_array().unwrap();
        let shown: Vec<_> = visuals
            .iter()
            .map(|visual| {
                (
                    visual["name"].as_str().unwrap(),
                    visual["query"].is_object(),
                )
            })
            .collect();
        assert_eq!(shown, [("second::good", true), ("second::bad", false)]);
    }

    #[test]
    fn a_tmdl_project_keeps_its_query_code_without_its_secrets() {
        fn copy(from: &Path, to: &Path) {
            std::fs::create_dir_all(to).unwrap();
            for entry in std::fs::read_dir(from).unwrap() {
                let entry = entry.unwrap();
                let target = to.join(entry.file_name());
                if entry.file_type().unwrap().is_dir() {
                    copy(&entry.path(), &target);
                } else {
                    std::fs::copy(entry.path(), target).unwrap();
                }
            }
        }
        let workspace = tempfile::tempdir().unwrap();
        let project = workspace.path().join("project");
        copy(&synthetic_project(), &project);
        let definition = project.join("SyntheticSales.SemanticModel/definition");
        let sales = definition.join("tables/Sales.tmdl");
        let tmdl = std::fs::read_to_string(&sales).unwrap();
        std::fs::write(
            &sales,
            tmdl.replace("\"synthetic-server.example\"", "Server").replace(
                "Native = ",
                "Rates = Web.Contents(\"https://example.com/rates\", [Headers=[Authorization=\"Bearer canary-7f3a-canary-7f3a\"]]), Login = \"Password=canary-7f3a\", Native = ",
            ),
        )
        .unwrap();
        std::fs::write(
            definition.join("expressions.tmdl"),
            "expression Server = \"synthetic-server.example\" meta [IsParameterQuery=true, Type=\"Text\"]\n\tlineageTag: 1\n\nexpression Unused =\n\t\tlet\n\t\t\ta = 1\n\t\tin\n\t\t\ta\n\tlineageTag: 2\n",
        )
        .unwrap();
        let ast = imported_project(&project).unwrap();
        let (ast, _) = migration::credentials::sanitize_source_ast(
            ast,
            migration::credentials::AttributeScope::All,
        )
        .unwrap();
        let model = json!({"entities": [{"name": "Sales", "fields": [
            {"name": "Amount", "data_type": "decimal", "source_column": "Amount", "expression": null}]}]});
        let sources = migration::connections::powerbi::sources(&ast, &model);
        let code = &sources[0].code;
        assert!(!format!("{code:?}").contains("canary"));
        assert_eq!(
            code.origins[0].location,
            ["synthetic-server.example", "SyntheticDB"]
        );
        assert_eq!(code.origins[1].location, ["https://example.com/rates"]);
        let names: Vec<_> = code.queries.iter().map(|query| &query.name).collect();
        assert_eq!(names, ["Sales", "Server"]);
        assert!(code.queries[0].text.ends_with("\nin\n\tNative"));
        assert!(
            code.queries[1]
                .text
                .starts_with("\"synthetic-server.example\"")
        );
    }

    async fn compiled_template(layout: Value) -> PowerBiCompilation {
        let schema = json!({"model": {"tables": [
            {"name": "Sales", "columns": [{"name": "Region", "dataType": "string"}]}]}});
        let ast =
            imported_template(&[("DataModelSchema", schema), ("Report/Layout", layout)]).unwrap();
        Native
            .compile_native(&ast, sample_model(), Vec::new())
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn a_template_in_the_new_report_format_keeps_its_pages() {
        let schema = json!({"model": {"tables": [
            {"name": "Sales", "columns": [{"name": "Region", "dataType": "string"}],
             "measures": [{"name": "Total", "expression": "1"}]},
            {"name": "Time", "columns": [{"name": "Item", "dataType": "string"}],
             "calculationGroup": {"calculationItems": []}},
        ]}});
        let total = json!({"field": {"Measure": {
            "Expression": {"SourceRef": {"Entity": "Sales"}}, "Property": "Total"}}});
        let average = json!({"field": {"NativeVisualCalculation": {
            "Language": "dax", "Expression": "MOVINGAVERAGE([Total], 3)", "Name": "Average"}}});
        let visual = json!({"name": "v1", "position": {"x": 1, "y": 2, "width": 30, "height": 40},
            "visual": {"visualType": "card", "query": {"queryState": {
                "Values": {"projections": [total, average]}}}}});
        let mut members = vec![
            ("DataModelSchema", schema),
            ("Report/definition/report.json", json!({})),
            (
                "Report/definition/pages/pages.json",
                json!({"pageOrder": ["p1"]}),
            ),
            (
                "Report/definition/pages/p1/page.json",
                json!({"name": "p1", "displayName": "Overview", "width": 1280, "height": 720}),
            ),
            ("Report/definition/pages/p1/visuals/v1/visual.json", visual),
        ];
        let ast = imported_template(&members).unwrap();
        assert_eq!(ast.metadata["calculation_groups"], json!(["Time"]));
        assert_eq!(ast.metadata["visual_calculations"], json!(["Average"]));
        let compiled = Native
            .compile_native(&ast, sample_model(), Vec::new())
            .await
            .unwrap();
        let pages = compiled.presentation_ir["pages"].as_array().unwrap();
        assert_eq!(pages.len(), 1);
        assert_eq!(pages[0]["page_id"], "p1");
        let visuals = compiled.render_plan["visuals"].as_array().unwrap();
        assert_eq!(visuals.len(), 1);
        let selected = visuals[0]["query"]["select"].as_array().unwrap();
        assert_eq!(selected.len(), 1);
        assert_eq!(selected[0]["expression"]["name"], "Total");

        members.truncate(2);
        let error = imported_template(&members).unwrap_err();
        assert_eq!(error.code, "MIGRATION_INPUT_ARCHIVE");
    }

    #[tokio::test]
    async fn a_template_hides_what_its_author_hid_until_a_bookmark_shows_it() {
        let literal = |value: &str| json!({"expr": {"Literal": {"Value": value}}});
        let visual = |x: u64, name: &str, single: Value| json!({"x": x, "config": json!({"name": name, "singleVisual": single}).to_string()});
        let from = json!([{"Name": "s", "Entity": "Sales", "Type": 0}]);
        let grouped = json!({"name": "card", "parentGroupName": "group", "singleVisual": {
            "visualType": "card", "projections": {"Values": [{"queryRef": "Sales.Total"}]},
            "prototypeQuery": {"From": from, "Select": [{"Name": "Sales.Total", "Measure": {
                "Expression": {"SourceRef": {"Source": "s"}}, "Property": "Total"}}]},
        }});
        let region = json!([{"Name": "Sales.Region", "Column": {
            "Expression": {"SourceRef": {"Source": "s"}}, "Property": "Region"}}]);
        let slicer = json!({
            "visualType": "slicer", "display": {"mode": "hidden"},
            "projections": {"Values": [{"queryRef": "Sales.Region"}]},
            "prototypeQuery": {"From": from, "Select": region},
            "objects": {"general": [{"properties": {"filter": {"filter": {"From": from, "Where": [
                {"Condition": {"In": {
                    "Expressions": [{"Column": {"Expression": {"SourceRef": {"Source": "s"}}, "Property": "Region"}}],
                    "Values": [[{"Literal": {"Value": "'West'"}}]],
                }}},
            ]}}}}]},
        });
        let button = json!({"visualType": "actionButton", "vcObjects": {"visualLink": [{"properties": {
            "show": literal("true"), "type": literal("'Bookmark'"), "bookmark": literal("'b1'"),
        }}]}});
        let bookmark = json!({"name": "b1", "options": {"suppressData": true}, "explorationState": {
            "activeSection": "s1", "sections": {"s1": {"visualContainerGroups": {"group": {}}}},
        }});
        let compiled = compiled_template(json!({
            "config": json!({"bookmarks": [bookmark]}).to_string(),
            "sections": [{"name": "s1", "displayName": "Page", "visualContainers": [
                {"x": 5, "config": grouped.to_string()},
                {"x": 100, "config": json!({"name": "group", "singleVisualGroup": {"isHidden": true}}).to_string()},
                visual(7, "region", slicer),
                visual(3, "open", button),
            ]}],
        }))
        .await;
        let shown: Vec<(&str, bool, f64)> = compiled.presentation_ir["pages"][0]["visuals"]
            .as_array()
            .unwrap()
            .iter()
            .map(|visual| {
                (
                    visual["visual_id"].as_str().unwrap(),
                    visual["is_visible"].as_bool().unwrap(),
                    visual["geometry"]["x"].as_f64().unwrap(),
                )
            })
            .collect();
        assert_eq!(
            shown,
            [
                ("s1::card", false, 105.0),
                ("s1::group", false, 100.0),
                ("s1::region", false, 7.0),
                ("s1::open", true, 3.0),
            ]
        );
        let page = &compiled.interaction_ir["pages"][0];
        assert_eq!(
            page["navigations"][0]["parameters"],
            json!({"show": ["s1::card"], "hide": []})
        );
        assert_eq!(page["filters"][0]["values"], json!(["West"]));
        let card = compiled.render_plan["visuals"]
            .as_array()
            .unwrap()
            .iter()
            .find(|visual| visual["name"] == "s1::card")
            .unwrap();
        assert_eq!(card["query"]["filters"].as_array().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn a_template_with_two_cards_keeps_both_and_their_aggregates() {
        let card = |name: &str, reference: &str, function: u64| {
            json!({"config": json!({"name": name, "singleVisual": {
                "visualType": "card",
                "projections": {"Values": [{"queryRef": reference}]},
                "prototypeQuery": {
                    "From": [{"Name": "s", "Entity": "Sales", "Type": 0}],
                    "Select": [{"Name": reference, "Aggregation": {
                        "Function": function,
                        "Expression": {"Column": {
                            "Expression": {"SourceRef": {"Source": "s"}}, "Property": "Region",
                        }},
                    }}],
                }
            }}).to_string()})
        };
        let layout = json!({"sections": [{"name": "Page", "visualContainers": [
            card("first", "Count(Sales.Region)", 2),
            card("second", "CountNonNull(Sales.Region)", 5),
        ]}]});
        let compiled = compiled_template(layout).await;
        let found: Vec<(&str, &str)> = compiled.render_plan["visuals"]
            .as_array()
            .unwrap()
            .iter()
            .map(|visual| {
                (
                    visual["name"].as_str().unwrap(),
                    visual["query"]["select"][0]["expression"]["name"]
                        .as_str()
                        .unwrap(),
                )
            })
            .collect();
        assert_eq!(
            found,
            [("Page::first", "count_distinct"), ("Page::second", "count")]
        );
    }

    #[tokio::test]
    async fn a_report_filter_on_existing_rows_reaches_the_query() {
        let source = |name: &str| json!({"SourceRef": {"Source": name}});
        let from = json!([
            {"Name": "c", "Entity": "Calendar", "Type": 0}, {"Name": "s", "Entity": "Sales", "Type": 0},
        ]);
        let filter = json!([{"type": "Passthrough", "filter": {"Version": 2, "From": from, "Where": [{
            "Condition": {"Exists": {"Expression": source("s")}}, "Target": [source("c")],
        }]}}]);
        let line = json!({"name": "line", "singleVisual": {
            "visualType": "lineChart",
            "projections": {"Category": [{"queryRef": "Calendar.Date"}], "Y": [{"queryRef": "Sales.Total"}]},
            "prototypeQuery": {"From": from, "Select": [
                {"Name": "Calendar.Date", "Column": {"Expression": source("c"), "Property": "Date"}},
                {"Name": "Sales.Total", "Measure": {"Expression": source("s"), "Property": "Total"}},
            ]},
        }});
        let mut model = sample_model();
        for entity in model["entities"].as_array_mut().unwrap() {
            entity["fields"]
                .as_array_mut()
                .unwrap()
                .push(json!({"name": "Date", "data_type": "date", "expression": null}));
        }
        let schema = json!({"model": {"tables": [
            {"name": "Sales", "columns": [{"name": "Date", "dataType": "dateTime"}]}]}});
        let layout = json!({"sections": [{"name": "s1", "displayName": "Page", "visualContainers": [
            {"filters": filter.to_string(), "config": line.to_string()},
        ]}]});
        let ast =
            imported_template(&[("DataModelSchema", schema), ("Report/Layout", layout)]).unwrap();
        let compiled = Native
            .compile_native(&ast, model, Vec::new())
            .await
            .unwrap();
        let operators: Vec<&str> = compiled.render_plan["visuals"][0]["query"]["filters"]
            .as_array()
            .unwrap()
            .iter()
            .map(|item| item["op"].as_str().unwrap())
            .collect();
        assert_eq!(operators, ["is_not_null", "gt"]);
    }

    #[tokio::test]
    async fn a_template_applies_its_filters_or_says_why_a_visual_has_no_numbers() {
        let source = json!({"SourceRef": {"Source": "s"}});
        let from = json!([{"Name": "s", "Entity": "Sales", "Type": 0}]);
        let region = json!({"Column": {"Expression": source, "Property": "Region"}});
        let saved = |condition: Value| {
            json!([{"filter": {"From": from, "Where": [{"Condition": condition}]}}]).to_string()
        };
        let keeps = |value: &str| {
            saved(json!({"In": {
                "Expressions": [region], "Values": [[{"Literal": {"Value": value}}]],
            }}))
        };
        let card = |name: &str, filters: String| {
            json!({"filters": filters, "config": json!({"name": name, "singleVisual": {
                "visualType": "card",
                "projections": {"Values": [{"queryRef": "Sales.Total"}]},
                "prototypeQuery": {"From": from, "Select": [{"Name": "Sales.Total", "Measure": {
                    "Expression": source, "Property": "Total",
                }}]},
            }}).to_string()})
        };
        let unknown = saved(json!({"EndsWith": {
            "Left": region, "Right": {"Literal": {"Value": "'t'"}},
        }}));
        let compiled = compiled_template(json!({
            "filters": keeps("'North'"),
            "sections": [{
                "name": "s1", "displayName": "Page",
                "config": json!({"visibility": 1}).to_string(),
                "filters": keeps("'East'"),
                "visualContainers": [
                    card("filtered", keeps("'West'")),
                    card("unknown", unknown),
                ],
            }],
        }))
        .await;
        let page = &compiled.presentation_ir["pages"][0];
        assert_eq!(page["is_hidden"], true);
        let reason =
            |index: usize| &page["visuals"][index]["properties"]["query_unavailable_reason"];
        assert!(reason(0).is_null());
        assert_eq!(
            reason(1),
            "Its data is not shown because one of its filters could not be converted."
        );
        assert!(
            compiled
                .notes
                .iter()
                .any(|note| note.contains("its condition could not be converted"))
        );
        let filters = &compiled.render_plan["visuals"][0]["query"]["filters"];
        assert_eq!(filters.as_array().unwrap().len(), 3);
        let shown = filters.to_string();
        for region in ["North", "East", "West"] {
            assert!(shown.contains(region), "{region}");
        }
    }

    #[tokio::test]
    async fn omitted_columns_are_reported_before_other_notes() {
        let mut ast = sample_ast();
        ast.metadata.insert(
            "omitted_columns".to_owned(),
            json!([
                {"table": "Store", "name": "Photo", "data_type": "binary"},
                {"table": "Store", "name": "Rate", "data_type": "unavailable"},
            ]),
        );
        let compiled = Native
            .compile_native(&ast, sample_model(), vec!["note-1".to_owned()])
            .await
            .unwrap();
        assert_eq!(
            compiled.notes[..3],
            [
                "column Store.Photo: binary data is not supported, so visuals that use it show no data",
                "column Store.Rate: its calculation has an error in Power BI, so visuals that use it show no data",
                "note-1"
            ]
        );
    }

    #[test]
    fn pbip_calendar_levels_keep_year_and_month_distinct() {
        let node = |tag: &str, name: &str, attrs: Value| {
            let mut item = SourceNode::power_bi(name.into(), "field", tag, name);
            item.attributes = object(attrs);
            item
        };
        let mut fact = node("table", "Sales", json!({}));
        fact.children.push(node("column", "Ordered", json!({
            "data_type_hint":"datetime", "variations":[{"name":"V","relationship":"r","default_hierarchy":"Local.Dates"}]
        })));
        let mut link = node(
            "relationship",
            "r",
            json!({
                "from_table":"Sales","from_columns":["Ordered"],"to_table":"Local","to_columns":["Date"],
                "is_active":true,"cross_filter":"single","cardinality":"many_to_one"
            }),
        );
        link.raw_payload = Some(object(
            json!({"properties":{"joinOnDateBehavior":"datePartOnly"}}),
        ));
        let mut local = node("table", "Local", json!({}));
        local.children = vec![
            node(
                "annotation",
                "__PBI_LocalDateTable",
                json!({"value":"true"}),
            ),
            node(
                "partition",
                "P",
                json!({"source_kind":"calculated","source_expression":"Calendar(Date(Year(MIN('Sales'[Ordered])), 1, 1), Date(Year(MAX('Sales'[Ordered])), 12, 31))"}),
            ),
            node("column", "Date", json!({"data_type_hint":"datetime"})),
            node(
                "calculated_column",
                "Y",
                json!({"expression":"YEAR([Date])"}),
            ),
            node(
                "calculated_column",
                "M",
                json!({"expression":"MONTH([Date])"}),
            ),
            node(
                "hierarchy",
                "Dates",
                json!({"levels":["Year","Month"],"level_columns":["Y","M"]}),
            ),
        ];
        let resolved = pbir_auto_date_levels(&[&fact, &local, &link]);
        for (level, expected) in [("Year", "year"), ("Month", "month")] {
            let key = ["Sales", "Ordered", "V", "Dates", level].map(str::to_owned);
            let (table, target, date) = resolved[key.as_slice()].as_ref().unwrap();
            assert_eq!(table, "Local");
            assert_eq!(auto_date_part(&local, target, date, 0), Some(expected));
        }
    }

    #[test]
    fn an_automatic_date_level_follows_the_only_active_date_relationship() {
        let node = |id: &str, kind: &str, tag: &str, name: &str| {
            SourceNode::power_bi(id.into(), kind, tag, name)
        };
        let mut hierarchy = node("h", "field", "hierarchy", "Date Hierarchy");
        hierarchy.attributes = object(json!({"levels": ["Month"], "level_columns": ["Month"]}));
        let mut table = node("t", "datasource", "table", "LocalDateTable_a");
        table.children = vec![hierarchy];
        let mut visual = node("v", "visual", "visual", "v");
        visual.raw_payload = Some(object(json!({"pbix_bindings": [{
            "kind": "HierarchyLevel", "entity": "Sales", "property": "Month",
            "hierarchy": "Date Hierarchy", "variation": ["Ordered", "Variation"],
        }]})));
        let link = |column: &str, active: bool| {
            json!({
                "from_entity": "Sales", "from_fields": [column], "to_entity": "LocalDateTable_a",
                "to_fields": ["Date"], "active": active, "cardinality": "many_to_one",
            })
        };
        let levels = |links: Vec<Value>| {
            let mut model = json!({"entities": [], "relationships": links});
            resolve_variation_levels(&[&table, &visual], &mut model)
                .unwrap()
                .into_values()
                .collect::<Vec<_>>()
        };
        assert_eq!(
            levels(vec![link("Ordered", true), link("Shipped", true)]),
            [("LocalDateTable_a".to_owned(), "Month".to_owned())]
        );
        assert!(levels(vec![link("Ordered", false)]).is_empty());
        assert!(levels(vec![link("Ordered", true), link("Ordered", true)]).is_empty());
    }

    #[tokio::test]
    async fn a_share_of_the_grand_total_is_queried_next_to_its_groups() {
        let mut ast = sample_ast();
        let mut page = ast.root.children.pop().unwrap();
        page.children[0].children.clear();
        page.children[0].raw_payload = Some(object(json!({"pbix_bindings": [
            {"kind": "Column", "entity": "Sales", "property": "Region", "aggregation": null, "role": "Category"},
            {"kind": "Share", "entity": "Sales", "property": "Total", "aggregation": null, "role": "Y"},
        ]})));
        ast.root.children = vec![page];
        let compiled = Native
            .compile_native(&ast, sample_model(), Vec::new())
            .await
            .unwrap();
        let query = &compiled.render_plan["visuals"][0]["query"];
        let shown = query.to_string();
        assert_eq!(query["group_by"].as_array().unwrap().len(), 1);
        assert!(shown.contains("%GT Total"));
        let metrics = compiled.semantic_model["metrics"].as_array().unwrap();
        assert!(metrics.iter().any(|metric| metric["name"] == "%GT Total"));
    }

    #[test]
    fn a_share_of_the_grand_total_becomes_a_measure() {
        let share = |property: &str, aggregation: Value| json!({"kind": "Share", "entity": "Sales", "property": property, "aggregation": aggregation, "role": "Y"});
        let visual = |filter: Value| {
            let mut child = SourceNode::power_bi("f".into(), "filter", "filter", "f");
            child.raw_payload = Some(object(filter));
            let mut node = SourceNode::power_bi("v".into(), "visual", "visual", "v");
            node.raw_payload = Some(object(json!({"pbix_bindings": [
                share("Total", Value::Null), share("Amount", json!("sum")), share("Missing", Value::Null),
            ]})));
            node.children = vec![child];
            node
        };
        let mut model = sample_model();
        let before = model["metrics"].as_array().unwrap().len();
        let plain = visual(json!({"field": {}, "filter": {}}));
        let found = resolve_shares(&[&plain, &plain], &mut model);
        let names = found[&1]
            .as_array()
            .unwrap()
            .iter()
            .map(|item| format!("{} {}", item["kind"], item["property"]))
            .collect::<Vec<_>>();
        assert_eq!(
            names,
            [
                r#""Measure" "%GT Total""#,
                r#""Measure" "%GT Amount""#,
                r#""Share" "Missing""#
            ]
        );
        let metrics = model["metrics"].as_array().unwrap();
        assert_eq!(metrics.len(), before + 2);
        let added = &metrics[before]["expression"];
        assert_eq!(
            (&added["kind"], &added["op"]),
            (&json!("binary"), &json!("div"))
        );
        assert_eq!(added["children"][1]["name"], "all_selected");
        assert_eq!(added["children"][1]["children"][0], added["children"][0]);
        let ranked = visual(json!({"type": "TopN", "field": {}, "filter": {}}));
        assert!(resolve_shares(&[&ranked], &mut model).is_empty());
        model["entities"][0]["fields"][0]["name"] = json!("%GT Total");
        let found = resolve_shares(&[&plain], &mut model);
        assert_eq!(found[&0][0]["property"], "%GT Total (Sales)");
        model["entities"][0]["fields"][0]["name"] = json!("%GT Total (Sales)");
        model["entities"][1]["fields"][0]["name"] = json!("%GT Total");
        assert_eq!(
            resolve_shares(&[&plain], &mut model)[&0][0]["kind"],
            "Share"
        );
    }

    #[test]
    fn shares_of_the_same_field_name_in_two_tables_are_both_kept() {
        let mut model = sample_model();
        model["entities"][1]["fields"][0]["name"] = json!("Amount");
        let share = |table: &str| json!({"kind": "Share", "entity": table, "property": "Amount", "aggregation": "sum", "role": "Y"});
        let mut visual = SourceNode::power_bi("v".into(), "visual", "visual", "v");
        visual.raw_payload = Some(object(
            json!({"pbix_bindings": [share("Sales"), share("Calendar"), share("Calendar")]}),
        ));
        let before = items(&model, "metrics").len();
        let found = resolve_shares(&[&visual], &mut model);
        let names: Vec<_> = found[&0]
            .as_array()
            .unwrap()
            .iter()
            .map(|item| text_field(item, "property"))
            .collect();
        assert_eq!(
            names,
            [
                "%GT Amount",
                "%GT Amount (Calendar)",
                "%GT Amount (Calendar)"
            ]
        );
        let added = &items(&model, "metrics")[before..];
        assert_eq!(added.len(), 2);
        for (metric, table) in added.iter().zip(["Sales", "Calendar"]) {
            assert_eq!(metric["entity"], table);
            assert_eq!(
                metric["expression"]["children"][0]["children"][0]["entity"],
                table
            );
            assert_eq!(metric["hidden"], true);
            assert_eq!(metric["format_string"], "0.00%");
        }
    }

    #[test]
    fn a_crash_while_reading_a_pbix_is_not_reported_as_a_bad_file() {
        let status =
            |error| migration::powerbi_import::pbix_failure(pbix_import_failure(error)).status;
        assert_eq!(status(ServiceError::internal("worker panicked")), 500);
        for (refused, expected) in [
            (pbix::PbixModelError::invalid("empty_text"), 422),
            (pbix::PbixModelError::budget("timeout"), 422),
            (pbix::PbixModelError::failed("IOError"), 503),
        ] {
            assert_eq!(status(refused.into()), expected);
        }
    }

    #[test]
    fn column_settings_fall_back_to_the_project_properties() {
        let mut column = SourceNode::power_bi("c".into(), "field", "column", "Month");
        column.raw_payload = Some(object(
            json!({"properties": {"formatString": "MMM", "sortByColumn": "'Month No'"}}),
        ));
        assert_eq!(column_format(&column).as_deref(), Some("MMM"));
        assert_eq!(column_sort_by(&column).as_deref(), Some("Month No"));
    }

    #[test]
    fn semantic_filters_are_rejected_before_compiler_invocation() {
        let mut model = sample_model();
        model["filters"] = json!([{"name": "f1"}]);
        let mut tables = TextTables::default();
        assert!(build_model_request(&model, &mut tables).is_err());
    }
}
