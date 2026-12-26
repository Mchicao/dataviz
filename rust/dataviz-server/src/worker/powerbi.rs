use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs::File;
use std::path::Path;

use super::{Native, blocking, cache, invoke, rejected};
use arrow_array::{
    Array, BooleanArray, Date32Array, Decimal128Array, Float32Array, Float64Array, Int8Array,
    Int16Array, Int32Array, Int64Array, LargeStringArray, StringArray, StringViewArray,
    TimestampMicrosecondArray, TimestampMillisecondArray, TimestampNanosecondArray,
    TimestampSecondArray, UInt8Array, UInt16Array, UInt32Array, UInt64Array,
};
use arrow_schema::{DataType as ArrowType, TimeUnit};
use async_trait::async_trait;
use chrono::{DateTime, NaiveDate, TimeDelta, Utc};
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
        HydrationLimits, PbipFile, PbipProjectBuilder, PbipProjectRequest, PbixImportFailure,
        PbixImporter, PowerBiCompilation, PowerBiImport, PowerBiProjectReader,
        PowerBiRenderPlanCompiler, PowerBiSourceDiagnosis,
    },
    pyjson::repr_character,
    render_plan::{direct_lookups, filter_reach, related_lookups},
    source_ast::{POWER_BI, SCHEMA_VERSION as SOURCE_AST_SCHEMA_VERSION, SourceAst, SourceNode},
};
use dataviz_service_pbix as pbix;
use parquet::arrow::arrow_reader::ParquetRecordBatchReaderBuilder;
use pbip_exporter as exporter;
use pbir_importer as importer;
use serde_json::{Map, Value, json};

fn format_decimal_i128(value: i128, scale: i8) -> String {
    if scale <= 0 {
        return value.to_string();
    }
    let scale = scale as usize;
    let neg = value < 0;
    let digits = value.unsigned_abs().to_string();
    let mut out = if neg {
        String::from("-")
    } else {
        String::new()
    };
    if digits.len() <= scale {
        out.push_str("0.");
        for _ in 0..(scale - digits.len()) {
            out.push('0');
        }
        out.push_str(&digits);
    } else {
        let split = digits.len() - scale;
        out.push_str(&digits[..split]);
        out.push('.');
        out.push_str(&digits[split..]);
    }
    out
}

fn arrow_cell_json(col: &dyn Array, row: usize) -> Value {
    if col.is_null(row) {
        return Value::Null;
    }
    match col.data_type() {
        ArrowType::Boolean => json!(
            col.as_any()
                .downcast_ref::<BooleanArray>()
                .unwrap()
                .value(row)
        ),
        ArrowType::Int8 => json!(col.as_any().downcast_ref::<Int8Array>().unwrap().value(row)),
        ArrowType::Int16 => json!(
            col.as_any()
                .downcast_ref::<Int16Array>()
                .unwrap()
                .value(row)
        ),
        ArrowType::Int32 => json!(
            col.as_any()
                .downcast_ref::<Int32Array>()
                .unwrap()
                .value(row)
        ),
        ArrowType::Int64 => json!(
            col.as_any()
                .downcast_ref::<Int64Array>()
                .unwrap()
                .value(row)
        ),
        ArrowType::UInt8 => json!(
            col.as_any()
                .downcast_ref::<UInt8Array>()
                .unwrap()
                .value(row)
        ),
        ArrowType::UInt16 => json!(
            col.as_any()
                .downcast_ref::<UInt16Array>()
                .unwrap()
                .value(row)
        ),
        ArrowType::UInt32 => json!(
            col.as_any()
                .downcast_ref::<UInt32Array>()
                .unwrap()
                .value(row)
        ),
        ArrowType::UInt64 => json!(
            col.as_any()
                .downcast_ref::<UInt64Array>()
                .unwrap()
                .value(row)
        ),
        ArrowType::Float32 => {
            let v = f64::from(
                col.as_any()
                    .downcast_ref::<Float32Array>()
                    .unwrap()
                    .value(row),
            );
            if v.is_finite() { json!(v) } else { Value::Null }
        }
        ArrowType::Float64 => {
            let v = col
                .as_any()
                .downcast_ref::<Float64Array>()
                .unwrap()
                .value(row);
            if v.is_finite() { json!(v) } else { Value::Null }
        }
        ArrowType::Utf8 => json!(
            col.as_any()
                .downcast_ref::<StringArray>()
                .unwrap()
                .value(row)
        ),
        ArrowType::LargeUtf8 => json!(
            col.as_any()
                .downcast_ref::<LargeStringArray>()
                .unwrap()
                .value(row)
        ),
        ArrowType::Utf8View => json!(
            col.as_any()
                .downcast_ref::<StringViewArray>()
                .unwrap()
                .value(row)
        ),
        ArrowType::Date32 => {
            let days = col
                .as_any()
                .downcast_ref::<Date32Array>()
                .unwrap()
                .value(row);
            NaiveDate::from_ymd_opt(1970, 1, 1)
                .and_then(|epoch| epoch.checked_add_signed(TimeDelta::days(i64::from(days))))
                .map_or(Value::Null, |d| json!(d.format("%Y-%m-%d").to_string()))
        }
        ArrowType::Decimal128(_, scale) => {
            let v = col
                .as_any()
                .downcast_ref::<Decimal128Array>()
                .unwrap()
                .value(row);
            json!(format_decimal_i128(v, *scale))
        }
        ArrowType::Timestamp(unit, tz) => {
            let dt = match unit {
                TimeUnit::Second => DateTime::<Utc>::from_timestamp(
                    col.as_any()
                        .downcast_ref::<TimestampSecondArray>()
                        .unwrap()
                        .value(row),
                    0,
                ),
                TimeUnit::Millisecond => DateTime::<Utc>::from_timestamp_millis(
                    col.as_any()
                        .downcast_ref::<TimestampMillisecondArray>()
                        .unwrap()
                        .value(row),
                ),
                TimeUnit::Microsecond => DateTime::<Utc>::from_timestamp_micros(
                    col.as_any()
                        .downcast_ref::<TimestampMicrosecondArray>()
                        .unwrap()
                        .value(row),
                ),
                TimeUnit::Nanosecond => Some(DateTime::<Utc>::from_timestamp_nanos(
                    col.as_any()
                        .downcast_ref::<TimestampNanosecondArray>()
                        .unwrap()
                        .value(row),
                )),
            };
            dt.map_or(Value::Null, |ts| {
                let text = if tz.is_some() {
                    ts.to_rfc3339()
                } else {
                    ts.naive_utc().format("%Y-%m-%dT%H:%M:%S%.f").to_string()
                };
                json!(text)
            })
        }
        _ => Value::Null,
    }
}

fn export_dataset(ds: &MaterializedDataset) -> ServiceResult<exporter::model::Dataset> {
    let file = File::open(&ds.parquet_path).map_err(ServiceError::internal)?;
    let builder = ParquetRecordBatchReaderBuilder::try_new(file).map_err(ServiceError::internal)?;
    let columns: Vec<String> = builder
        .schema()
        .fields()
        .iter()
        .map(|f| f.name().clone())
        .collect();
    let reader = builder.build().map_err(ServiceError::internal)?;
    let mut rows = Vec::with_capacity(ds.row_count);
    for batch in reader {
        let batch = batch.map_err(ServiceError::internal)?;
        for r in 0..batch.num_rows() {
            let mut row = Vec::with_capacity(batch.num_columns());
            for c in 0..batch.num_columns() {
                row.push(arrow_cell_json(batch.column(c).as_ref(), r));
            }
            rows.push(row);
        }
    }
    Ok(exporter::model::Dataset {
        name: ds.name.clone(),
        columns,
        rows,
    })
}

#[async_trait]
impl PbipProjectBuilder for Native {
    async fn build_project(&self, request: PbipProjectRequest<'_>) -> ServiceResult<Vec<PbipFile>> {
        let owned_datasets = request.datasets.clone();
        let origin = request.origin.to_owned();
        let display_name = request.display_name.to_owned();
        let relationship_strategy = request.relationship_strategy.to_owned();
        let model = request.semantic_model.clone();
        let presentation = request.presentation.clone();
        let interaction = request.interaction.clone();
        blocking(move || {
            let datasets = owned_datasets
                .iter()
                .map(|(name, ds)| Ok((name.clone(), export_dataset(ds)?)))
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
            let files = exporter::build_project(&request, datasets)
                .map_err(|response| rejected(&response))?;
            Ok(files
                .into_iter()
                .map(|file| PbipFile {
                    relative_path: file.relative_path,
                    content: file.content,
                })
                .collect())
        })
        .await
    }
}

impl PowerBiProjectReader for Native {
    fn import_project(&self, project: &Path, workspace_root: &Path) -> ServiceResult<SourceAst> {
        let value = importer::import_project(project, workspace_root).map_err(|err| {
            let code = importer::rejection_code(err.as_ref());
            if code == "input_limit" {
                migration::errors::invalid_migration_input(
                    "Power BI project exceeded input limits.",
                )
            } else {
                migration::errors::invalid_migration_input("Invalid Power BI project.")
            }
        })?;
        SourceAst::from_value(value).map_err(ServiceError::internal)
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

#[async_trait]
impl PbixImporter for Native {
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
        .map_err(|err| PbixImportFailure::Model {
            reason: err.message,
        })?;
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
const PLAN_SCHEMA_VERSION: &str = "1.0.0";
const AUTO_DATE_TABLE: &str = "LocalDateTable_";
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
    let Some(mut projections) = single
        .get("projections")
        .filter(|value| value.is_object())
        .cloned()
    else {
        return Value::Null;
    };
    let aggregates: HashMap<&str, &str> = single
        .get("prototypeQuery")
        .and_then(|query| query["Select"].as_array())
        .into_iter()
        .flatten()
        .filter_map(|item| {
            let function = usize::try_from(item["Aggregation"]["Function"].as_u64()?).ok()?;
            let aggregate =
                ["sum", "avg", "count_distinct", "min", "max", "count"].get(function)?;
            Some((item["Name"].as_str()?, *aggregate))
        })
        .collect();
    for item in projections
        .as_object_mut()
        .into_iter()
        .flat_map(Map::values_mut)
        .filter_map(Value::as_array_mut)
        .flatten()
    {
        if let Some(aggregate) = item["queryRef"]
            .as_str()
            .and_then(|name| aggregates.get(name))
        {
            item["aggregation"] = json!(aggregate);
        }
    }
    projections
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
    let text = value.and_then(Value::as_str)?;
    let trimmed = strip(text);
    let unquoted = if trimmed.len() >= 2 && trimmed.starts_with('\'') && trimmed.ends_with('\'') {
        trimmed[1..trimmed.len() - 1].replace("''", "'")
    } else {
        trimmed.to_owned()
    };
    (!unquoted.is_empty() && unquoted != node.name).then_some(unquoted)
}

fn split_property_ref(reference: &str) -> (String, String) {
    let trimmed = strip(reference);
    let Some((table, column)) = trimmed.rsplit_once('.') else {
        return (String::new(), String::new());
    };
    let unquote = |part: &str| -> String {
        let part = strip(part);
        if part.len() >= 2 && part.starts_with('\'') && part.ends_with('\'') {
            part[1..part.len() - 1].replace("''", "'")
        } else {
            part.to_owned()
        }
    };
    (unquote(table), unquote(column))
}

fn pbir_source_entity(expression: Option<&Value>) -> Option<&str> {
    let map = expression?.as_object()?;
    if map.len() != 1 {
        return None;
    }
    let source = map.get("SourceRef")?.as_object()?;
    if source.len() != 1 {
        return None;
    }
    source.get("Entity")?.as_str().filter(|s| !s.is_empty())
}

fn pbir_hierarchy_level_key(expression: &Value) -> ServiceResult<Vec<String>> {
    let invalid = || {
        migration::errors::invalid_migration_input(
            "Unsupported PBIR projection: HierarchyLevel shape",
        )
    };
    let map = expression.as_object().ok_or_else(invalid)?;
    if map.len() != 2 || !map.contains_key("Expression") || !map.contains_key("Level") {
        return Err(invalid());
    }
    let source = map
        .get("Expression")
        .and_then(Value::as_object)
        .filter(|s| s.len() == 1)
        .ok_or_else(invalid)?;
    let hierarchy = source
        .get("Hierarchy")
        .and_then(Value::as_object)
        .filter(|h| h.len() == 2 && h.contains_key("Expression") && h.contains_key("Hierarchy"))
        .ok_or_else(invalid)?;
    let name = hierarchy
        .get("Hierarchy")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(invalid)?;
    let level = map
        .get("Level")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(invalid)?;
    let owner = hierarchy.get("Expression");
    if let Some(entity) = pbir_source_entity(owner) {
        return Ok(vec![entity.to_owned(), name.to_owned(), level.to_owned()]);
    }
    let variation = owner
        .and_then(Value::as_object)
        .filter(|o| o.len() == 1)
        .and_then(|o| o.get("PropertyVariationSource"))
        .and_then(Value::as_object)
        .filter(|v| {
            v.len() == 3
                && v.contains_key("Expression")
                && v.contains_key("Name")
                && v.contains_key("Property")
        })
        .ok_or_else(invalid)?;
    let entity = pbir_source_entity(variation.get("Expression")).ok_or_else(invalid)?;
    let variation_name = variation
        .get("Name")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(invalid)?;
    let column = variation
        .get("Property")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(invalid)?;
    Ok(vec![
        entity.to_owned(),
        column.to_owned(),
        variation_name.to_owned(),
        name.to_owned(),
        level.to_owned(),
    ])
}

fn query_state_fields(raw: Option<&Map<String, Value>>) -> Vec<&Value> {
    let Some(state) = raw
        .and_then(|r| r.get("visual"))
        .and_then(Value::as_object)
        .and_then(|v| v.get("query"))
        .and_then(Value::as_object)
        .and_then(|q| q.get("queryState"))
        .and_then(Value::as_object)
    else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for bucket in state.values() {
        let Some(projections) = bucket
            .as_object()
            .and_then(|b| b.get("projections"))
            .and_then(Value::as_array)
        else {
            continue;
        };
        for item in projections {
            if let Some(field) = item.as_object().and_then(|i| i.get("field")) {
                out.push(field);
            }
        }
    }
    out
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

fn auto_date_expression(part: &str, source: Value) -> Value {
    if part != "quarter_label" {
        return expr_json("func", part, "", Value::Null, "integer", "", vec![source]);
    }
    let quarter = expr_json(
        "func",
        "quarter",
        "",
        Value::Null,
        "integer",
        "",
        vec![source.clone()],
    );
    let text = expr_json(
        "func",
        "to_string",
        "",
        Value::Null,
        "string",
        "",
        vec![quarter],
    );
    let prefix = expr_json(
        "literal",
        "",
        "",
        Value::String("Qtr ".to_owned()),
        "string",
        "",
        Vec::new(),
    );
    let label = expr_json(
        "binary",
        "",
        "",
        Value::Null,
        "string",
        "concat",
        vec![prefix, text],
    );
    let blank = expr_json(
        "func",
        "is_blank",
        "",
        Value::Null,
        "boolean",
        "",
        vec![source],
    );
    let missing = expr_json("literal", "", "", Value::Null, "string", "", Vec::new());
    expr_json(
        "conditional",
        "",
        "",
        Value::Null,
        "string",
        "",
        vec![blank, missing, label],
    )
}

fn pbix_date_levels(
    nodes: &[&SourceNode],
    semantic_model: &Value,
) -> BTreeMap<Vec<String>, (String, String)> {
    let text = |value: &Value| value.as_str().map(str::to_owned);
    let mut asked = BTreeSet::new();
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
    let links = semantic_model["relationships"].as_array();
    asked
        .into_iter()
        .filter_map(|key| {
            let mut tables = links.into_iter().flatten().filter_map(|link| {
                (link["active"] == true
                    && link["cardinality"] == "many_to_one"
                    && link["from_entity"] == key[0].as_str()
                    && link["from_fields"] == json!([key[1]])
                    && link["to_fields"] == json!(["Date"]))
                .then(|| link["to_entity"].as_str())
                .flatten()
                .filter(|table| table.starts_with(AUTO_DATE_TABLE))
            });
            let table = tables.next()?.to_owned();
            if tables.next().is_some() {
                return None;
            }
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
    let metric = json!({
        "name": label,
        "entity": owner,
        "data_type": "decimal",
        "description": "",
        "format_string": "0.00%",
        "hidden": true,
        "expression": expr_json("binary", "", "", Value::Null, "unknown", "div", vec![part, whole]),
    });
    let taken = semantic_model["entities"]
        .as_array()?
        .iter()
        .any(|entity| find(&entity["fields"], &label).is_some());
    let free = find(&semantic_model["metrics"], &label).is_none_or(|known| known == metric);
    (!taken && free).then_some(metric)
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
    if let Some(entities) = semantic_model.get("entities").and_then(Value::as_array) {
        for entity in entities {
            let Some(entity_name) = entity.get("name").and_then(Value::as_str) else {
                continue;
            };
            if let Some(entity_fields) = entity.get("fields").and_then(Value::as_array) {
                for field in entity_fields {
                    if let Some(field_name) = field.get("name").and_then(Value::as_str) {
                        fields.insert(
                            (entity_name.to_owned(), field_name.to_owned()),
                            field.clone(),
                        );
                    }
                }
            }
        }
    }
    let mut targets = pbix_date_levels(nodes, semantic_model);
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
            "source_column": Value::Null,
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
    let kind = expr.get("kind").and_then(Value::as_str).unwrap_or("");
    let name = expr.get("name").and_then(Value::as_str).unwrap_or("");
    let entity = expr.get("entity").and_then(Value::as_str).unwrap_or("");
    tables.admit(name)?;
    tables.admit(entity)?;
    let root = arena.len();
    if root > MAX_EXPRESSION_NODES {
        return Err(ServiceError::internal(
            "PowerBI compiler expression budget exceeded.",
        ));
    }
    arena.push(json!([kind, name, entity, []]));
    let mut pending = vec![(expr, root)];
    while let Some((node, index)) = pending.pop() {
        let Some(children) = node.get("children").and_then(Value::as_array) else {
            continue;
        };
        for child in children {
            let position = arena.len();
            if position > MAX_EXPRESSION_NODES {
                return Err(ServiceError::internal(
                    "PowerBI compiler expression budget exceeded.",
                ));
            }
            let c_kind = child.get("kind").and_then(Value::as_str).unwrap_or("");
            let c_name = child.get("name").and_then(Value::as_str).unwrap_or("");
            let c_entity = child.get("entity").and_then(Value::as_str).unwrap_or("");
            tables.admit(c_name)?;
            tables.admit(c_entity)?;
            arena.push(json!([c_kind, c_name, c_entity, []]));
            if let Some(kids) = arena[index].get_mut(3).and_then(Value::as_array_mut) {
                kids.push(Value::from(position));
            }
            pending.push((child, position));
        }
    }
    Ok(root)
}

fn build_model_request(model: &Value, tables: &mut TextTables) -> ServiceResult<Value> {
    if model
        .get("filters")
        .and_then(Value::as_array)
        .is_some_and(|filters| !filters.is_empty())
    {
        return Err(migration::errors::invalid_migration_input(
            "PowerBI compiler semantic filters are unsupported.",
        ));
    }
    let name = model.get("name").and_then(Value::as_str).unwrap_or("");
    let schema_version = model
        .get("schema_version")
        .and_then(Value::as_str)
        .unwrap_or("");
    tables.admit(name)?;
    tables.admit(schema_version)?;
    let mut arena = Vec::new();
    let mut entities = Vec::new();
    for entity in model
        .get("entities")
        .and_then(Value::as_array)
        .map_or(&[][..], Vec::as_slice)
    {
        let entity_name = entity.get("name").and_then(Value::as_str).unwrap_or("");
        tables.admit(entity_name)?;
        let mut fields = Vec::new();
        for field in entity
            .get("fields")
            .and_then(Value::as_array)
            .map_or(&[][..], Vec::as_slice)
        {
            let field_name = field.get("name").and_then(Value::as_str).unwrap_or("");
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
    for metric in model
        .get("metrics")
        .and_then(Value::as_array)
        .map_or(&[][..], Vec::as_slice)
    {
        let metric_name = metric.get("name").and_then(Value::as_str).unwrap_or("");
        let entity = metric.get("entity").and_then(Value::as_str).unwrap_or("");
        let format_string = metric
            .get("format_string")
            .and_then(Value::as_str)
            .unwrap_or("");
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
    for param in model
        .get("parameters")
        .and_then(Value::as_array)
        .map_or(&[][..], Vec::as_slice)
    {
        let param_name = param.get("name").and_then(Value::as_str).unwrap_or("");
        tables.admit(param_name)?;
        parameters.push(Value::String(param_name.to_owned()));
    }
    let relationships = model
        .get("relationships")
        .and_then(Value::as_array)
        .map_or(0, Vec::len);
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
        "entities": entities,
        "metrics": metrics,
        "parameters": parameters,
        "nodes": arena,
    });
    if let Some(related) = related_lookups(model) {
        request["related_lookups"] = related;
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
            Some(format!(
                "column {}.{}: {} data is not supported; column omitted, dependent queries are unavailable",
                part("table")?,
                part("name")?,
                part("data_type")?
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
    let Some(metadata) = body.get_mut("metadata").and_then(Value::as_object_mut) else {
        return Err(ServiceError::internal(
            "PowerBI compiler preserved-filter section is malformed.",
        ));
    };
    let Some(entries) = metadata
        .get("raw_filters_preserved")
        .and_then(Value::as_array)
    else {
        return Err(ServiceError::internal(
            "PowerBI compiler preserved-filter section is malformed.",
        ));
    };
    let mut spliced = Vec::with_capacity(entries.len());
    for entry in entries {
        let Some(map) = entry.as_object() else {
            return Err(ServiceError::internal(
                "PowerBI compiler preserved-filter entry is malformed.",
            ));
        };
        if map
            .keys()
            .any(|key| !matches!(key.as_str(), "page_id" | "visual_id" | "raw_node"))
        {
            return Err(ServiceError::internal(
                "PowerBI compiler preserved-filter entry is malformed.",
            ));
        }
        let Some(index) = map
            .get("raw_node")
            .and_then(Value::as_u64)
            .and_then(|value| usize::try_from(value).ok())
        else {
            return Err(ServiceError::internal(
                "PowerBI compiler preserved-filter index is invalid.",
            ));
        };
        let Some(node) = nodes.get(index) else {
            return Err(ServiceError::internal(
                "PowerBI compiler preserved-filter index is invalid.",
            ));
        };
        let Some(raw_payload) = node.raw_payload.as_ref().filter(|_| node.kind == "filter") else {
            return Err(ServiceError::internal(
                "PowerBI compiler preserved-filter target is invalid.",
            ));
        };
        let mut item = Map::new();
        for (key, value) in map {
            if key != "raw_node" {
                item.insert(key.clone(), value.clone());
            }
        }
        item.insert("raw".to_owned(), Value::Object(raw_payload.clone()));
        spliced.push(Value::Object(item));
    }
    metadata.insert("raw_filters_preserved".to_owned(), Value::Array(spliced));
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
    let expected_keys = [
        "protocol",
        "status",
        "presentation",
        "interaction",
        "body",
        "notes",
        "destination",
    ];
    if map.len() != expected_keys.len() || expected_keys.iter().any(|key| !map.contains_key(*key)) {
        return Err(ServiceError::internal(
            "PowerBI compiler response shape is invalid.",
        ));
    }
    let notes_value = map
        .shift_remove("notes")
        .ok_or_else(|| ServiceError::internal("PowerBI compiler response missing notes."))?;
    let notes_array = notes_value
        .as_array()
        .ok_or_else(|| ServiceError::internal("PowerBI compiler notes must be an array."))?;
    let mut compiled_notes = Vec::with_capacity(notes_array.len());
    for entry in notes_array {
        let text = entry
            .as_str()
            .ok_or_else(|| ServiceError::internal("PowerBI compiler note must be a string."))?;
        compiled_notes.push(text.to_owned());
    }
    if compiled_notes.len() < semantic_notes.len()
        || compiled_notes[..semantic_notes.len()] != *semantic_notes
    {
        return Err(ServiceError::internal(
            "PowerBI compiler notes disagree with the semantic notes.",
        ));
    }
    let expected_envelope = json!({
        "schema_version": PLAN_SCHEMA_VERSION,
        "destination": COMPILER_DESTINATION,
        "origin": POWER_BI,
        "source_model": semantic_model.get("name").and_then(Value::as_str).unwrap_or(""),
        "source_schema_version": semantic_model.get("schema_version").and_then(Value::as_str).unwrap_or(""),
    });
    let envelope = map
        .shift_remove("destination")
        .ok_or_else(|| ServiceError::internal("PowerBI compiler response missing destination."))?;
    if envelope != expected_envelope {
        return Err(ServiceError::internal(
            "PowerBI compiler destination envelope disagrees.",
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
    let announced: Vec<(&str, &str, &str)> = presentation_ir
        .get("pages")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .flat_map(|page| {
            let page_id = page.get("page_id").and_then(Value::as_str).unwrap_or("");
            page.get("visuals")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter(|visual| {
                    visual["is_visible"] != false
                        || visual["intent"] == "slicer_filter"
                        || visual["properties"]["shown_by_action"] == true
                })
                .map(move |visual| {
                    (
                        visual
                            .get("visual_id")
                            .and_then(Value::as_str)
                            .unwrap_or(""),
                        page_id,
                        visual.get("title").and_then(Value::as_str).unwrap_or(""),
                    )
                })
        })
        .collect();
    let declared: Vec<(&str, &str, &str)> = body
        .get("visuals")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|visual| {
            (
                visual.get("name").and_then(Value::as_str).unwrap_or(""),
                visual.get("page").and_then(Value::as_str).unwrap_or(""),
                visual.get("title").and_then(Value::as_str).unwrap_or(""),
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
    use super::*;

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
        assert!(vis_node["a"]["projections"].is_object());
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

    #[tokio::test]
    async fn a_template_with_two_cards_keeps_both_and_their_aggregates() {
        use std::io::Write;
        let card = |name: &str, reference: &str, function: u64| {
            json!({"config": json!({"name": name, "singleVisual": {
                "visualType": "card",
                "projections": {"Values": [{"queryRef": reference}]},
                "prototypeQuery": {"Select": [{"Name": reference, "Aggregation": {
                    "Function": function,
                    "Expression": {"Column": {"Property": "Region"}}
                }}]}
            }}).to_string()})
        };
        let layout = json!({"sections": [{"name": "Page", "visualContainers": [
            card("first", "Count(Sales.Region)", 2),
            card("second", "CountNonNull(Sales.Region)", 5),
        ]}]});
        let schema = json!({"model": {"tables": [
            {"name": "Sales", "columns": [{"name": "Region", "dataType": "string"}]}]}});
        let workspace = tempfile::tempdir().unwrap();
        let source = workspace.path().join("source.pbit");
        let mut zip = zip::ZipWriter::new(File::create(&source).unwrap());
        for (name, body) in [("DataModelSchema", schema), ("Report/Layout", layout)] {
            zip.start_file(name, zip::write::SimpleFileOptions::default())
                .unwrap();
            zip.write_all(body.to_string().as_bytes()).unwrap();
        }
        zip.finish().unwrap();
        let ast = migration::pbit::import_pbit(
            &super::super::archive::Archives::default(),
            &source,
            workspace.path(),
            ArchiveLimits {
                max_files: 10,
                max_expanded_bytes: 65_536,
            },
        )
        .unwrap();
        let compiled = Native
            .compile_native(&ast, sample_model(), Vec::new())
            .await
            .unwrap();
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
    async fn omitted_columns_are_reported_before_other_notes() {
        let mut ast = sample_ast();
        ast.metadata.insert(
            "omitted_columns".to_owned(),
            json!([{"table": "Store", "name": "Photo", "data_type": "binary"}]),
        );
        let compiled = Native
            .compile_native(&ast, sample_model(), vec!["note-1".to_owned()])
            .await
            .unwrap();
        assert_eq!(
            compiled.notes[..2],
            [
                "column Store.Photo: binary data is not supported; column omitted, dependent queries are unavailable",
                "note-1"
            ]
        );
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
        assert_eq!(
            resolve_shares(&[&plain], &mut model)[&0][0]["kind"],
            "Share"
        );
    }

    #[test]
    fn semantic_filters_are_rejected_before_compiler_invocation() {
        let mut model = sample_model();
        model["filters"] = json!([{"name": "f1"}]);
        let mut tables = TextTables::default();
        assert!(build_model_request(&model, &mut tables).is_err());
    }
}
