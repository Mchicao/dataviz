use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use chrono::{DateTime, FixedOffset, NaiveTime};
use dataviz_dax_lowering::{
    calculated_columns, calendar_table, constructed_table, event_columns, project_table,
    refresh_plan,
};
use dataviz_pycompat::casefold;
use dataviz_service_core::{ServiceError, ServiceResult};
use serde::de::{self, DeserializeSeed, MapAccess, SeqAccess, Visitor};
use serde_json::{Number, Value};

use crate::evaluator::{EvaluatorConfig, ExcelQueryEvaluator};
use crate::model::{
    DEFAULT_MAX_EXPRESSION_BYTES, DEFAULT_MAX_OUTPUT_BYTES, DecodedTable, DecoderUnavailable,
    HydrationLimits, MAX_EXACT_INTEGER, NodeKind, PROTOCOL, PowerBIHydration, REDACTED, SourceAst,
    SourceNode, SourceStatus, SourceUnavailable,
};
use crate::parquet_io::{BoundTable, write_bound_table};
use crate::scalar::{Scalar, parse_iso_timestamp_naive};

mod lookup;

const CALCULATION_FIELD_KEYS: [&str; 5] =
    ["type", "name", "dataType", "expression", "sourceColumn"];
const CALCULATION_LINK_KEYS: [&str; 7] = [
    "is_active",
    "from_table",
    "to_table",
    "cardinality",
    "cross_filter",
    "from_columns",
    "to_columns",
];

#[derive(Debug, Clone)]
pub enum DecodeFailure {
    Source(SourceUnavailable),
    Decoder(DecoderUnavailable),
}

impl From<SourceUnavailable> for DecodeFailure {
    fn from(value: SourceUnavailable) -> Self {
        Self::Source(value)
    }
}

impl From<DecoderUnavailable> for DecodeFailure {
    fn from(value: DecoderUnavailable) -> Self {
        Self::Decoder(value)
    }
}

#[derive(Debug, Clone)]
pub struct EmbeddedMDecoder {
    pub sha256: Option<String>,
    pub timeout_seconds: f64,
    pub max_output_bytes: usize,
    pub max_expression_bytes: usize,
}

impl Default for EmbeddedMDecoder {
    fn default() -> Self {
        Self {
            sha256: None,
            timeout_seconds: 30.0,
            max_output_bytes: DEFAULT_MAX_OUTPUT_BYTES,
            max_expression_bytes: DEFAULT_MAX_EXPRESSION_BYTES,
        }
    }
}

impl EmbeddedMDecoder {
    pub fn in_process() -> Self {
        Self::default()
    }

    pub fn decode(
        &self,
        expression: &str,
        _timeout_seconds: f64,
        max_output_bytes: usize,
    ) -> Result<(DecodedTable, usize), DecodeFailure> {
        if expression.len() > self.max_expression_bytes {
            return Err(SourceUnavailable::new("m_budget").into());
        }
        let cap = self.max_output_bytes.min(max_output_bytes);
        let table = hyper_boundary::embedded::decode(expression)
            .map_err(|err| SourceUnavailable::new(format!("m_{}", err.code())))?;
        let rendered = hyper_boundary::embedded::render(&table, cap).map_err(|err| {
            SourceUnavailable::new(if err.code() == "budget" {
                "decoder_output_limit"
            } else {
                "m_invalid"
            })
        })?;
        let size = rendered.len();
        let decoded = parse_decoder_output(&rendered)?;
        Ok((decoded, size))
    }
}

pub fn parse_decoder_output(output: &[u8]) -> Result<DecodedTable, DecodeFailure> {
    let mut deserializer = serde_json::Deserializer::from_slice(output);
    let envelope = EnvelopeJsonSeed
        .deserialize(&mut deserializer)
        .map_err(|_| DecoderUnavailable::new("decoder_malformed_output"))?;
    deserializer
        .end()
        .map_err(|_| DecoderUnavailable::new("decoder_malformed_output"))?;

    let EnvValue::Object(map) = envelope else {
        return Err(DecoderUnavailable::new("decoder_protocol").into());
    };
    if !matches!(map.get("protocol"), Some(EnvValue::String(p)) if p == PROTOCOL) {
        return Err(DecoderUnavailable::new("decoder_protocol").into());
    }
    let Some(EnvValue::String(status)) = map.get("status") else {
        return Err(DecoderUnavailable::new("decoder_protocol").into());
    };
    if matches!(status.as_str(), "unsupported" | "invalid" | "budget") && map.len() == 2 {
        return Err(SourceUnavailable::new(format!("m_{status}")).into());
    }
    if status != "ok" || map.len() != 3 {
        return Err(DecoderUnavailable::new("decoder_protocol").into());
    }
    let Some(EnvValue::Object(table)) = map.get("table") else {
        return Err(DecoderUnavailable::new("decoder_protocol").into());
    };
    if table.len() != 3 {
        return Err(DecoderUnavailable::new("decoder_protocol").into());
    }
    let (
        Some(EnvValue::Array(raw_cols)),
        Some(EnvValue::Array(raw_types)),
        Some(EnvValue::Array(raw_rows)),
    ) = (table.get("columns"), table.get("types"), table.get("rows"))
    else {
        return Err(DecoderUnavailable::new("decoder_protocol").into());
    };
    if raw_cols.len() != raw_types.len() {
        return Err(DecoderUnavailable::new("decoder_protocol").into());
    }
    let mut columns = Vec::with_capacity(raw_cols.len());
    let mut seen = HashSet::with_capacity(raw_cols.len());
    for item in raw_cols {
        let EnvValue::String(name) = item else {
            return Err(DecoderUnavailable::new("decoder_protocol").into());
        };
        if name.is_empty() || !seen.insert(name.as_str()) {
            return Err(DecoderUnavailable::new("decoder_protocol").into());
        }
        columns.push(name.clone());
    }
    let mut types = Vec::with_capacity(raw_types.len());
    for item in raw_types {
        let EnvValue::String(kind) = item else {
            return Err(DecoderUnavailable::new("decoder_protocol").into());
        };
        if !matches!(kind.as_str(), "any" | "int64" | "text" | "logical") {
            return Err(DecoderUnavailable::new("decoder_protocol").into());
        }
        types.push(kind.clone());
    }
    let mut rows = Vec::with_capacity(raw_rows.len());
    for raw_row in raw_rows {
        let EnvValue::Array(cells) = raw_row else {
            return Err(DecoderUnavailable::new("decoder_protocol").into());
        };
        if cells.len() != columns.len() {
            return Err(DecoderUnavailable::new("decoder_protocol").into());
        }
        let mut row = Vec::with_capacity(cells.len());
        for (kind, cell) in types.iter().zip(cells) {
            let scalar = match (kind.as_str(), cell) {
                (_, EnvValue::Null) => Scalar::Null,
                ("any" | "int64", EnvValue::Int(i))
                    if i.unsigned_abs() <= MAX_EXACT_INTEGER as u64 =>
                {
                    Scalar::Int(*i)
                }
                ("any" | "text", EnvValue::String(s)) => Scalar::Text(s.clone()),
                ("any" | "logical", EnvValue::Bool(b)) => Scalar::Bool(*b),
                _ => return Err(DecoderUnavailable::new("decoder_protocol").into()),
            };
            row.push(scalar);
        }
        rows.push(row);
    }
    Ok(DecodedTable::new(columns, types, rows))
}

enum EnvValue {
    Null,
    Bool(bool),
    Int(i64),
    String(String),
    Array(Vec<EnvValue>),
    Object(BTreeMap<String, EnvValue>),
}

struct EnvelopeJsonSeed;

impl<'de> DeserializeSeed<'de> for EnvelopeJsonSeed {
    type Value = EnvValue;

    fn deserialize<D: de::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<Self::Value, D::Error> {
        deserializer.deserialize_any(self)
    }
}

impl<'de> Visitor<'de> for EnvelopeJsonSeed {
    type Value = EnvValue;

    fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("a strict embedded M envelope")
    }

    fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> {
        Ok(EnvValue::Null)
    }

    fn visit_bool<E: de::Error>(self, value: bool) -> Result<Self::Value, E> {
        Ok(EnvValue::Bool(value))
    }

    fn visit_i64<E: de::Error>(self, value: i64) -> Result<Self::Value, E> {
        Ok(EnvValue::Int(value))
    }

    fn visit_u64<E: de::Error>(self, value: u64) -> Result<Self::Value, E> {
        i64::try_from(value)
            .map(EnvValue::Int)
            .map_err(|_| E::custom("integer overflow"))
    }

    fn visit_f64<E: de::Error>(self, _value: f64) -> Result<Self::Value, E> {
        Err(E::custom("non-integer number"))
    }

    fn visit_str<E: de::Error>(self, value: &str) -> Result<Self::Value, E> {
        Ok(EnvValue::String(value.to_owned()))
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
        let mut items = Vec::new();
        while let Some(item) = seq.next_element_seed(EnvelopeJsonSeed)? {
            items.push(item);
        }
        Ok(EnvValue::Array(items))
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
        let mut obj = BTreeMap::new();
        while let Some(key) = map.next_key::<String>()? {
            if key == "$serde_json::private::Number" {
                return Err(de::Error::custom("non-integer number"));
            }
            if obj.contains_key(&key) {
                return Err(de::Error::custom("duplicate key"));
            }
            let value = map.next_value_seed(EnvelopeJsonSeed)?;
            obj.insert(key, value);
        }
        Ok(EnvValue::Object(obj))
    }
}

struct Accounting {
    limits: HydrationLimits,
    deadline: Instant,
    calls: usize,
    output_bytes: usize,
    rows: usize,
    cells: usize,
}

impl Accounting {
    fn new(limits: HydrationLimits) -> Self {
        let deadline = Instant::now() + Duration::from_secs_f64(limits.max_seconds);
        Self {
            limits,
            deadline,
            calls: 0,
            output_bytes: 0,
            rows: 0,
            cells: 0,
        }
    }

    fn decode(
        &mut self,
        decoder: &EmbeddedMDecoder,
        expression: &str,
    ) -> Result<DecodedTable, DecodeFailure> {
        let remaining = self
            .deadline
            .checked_duration_since(Instant::now())
            .ok_or_else(|| DecoderUnavailable::new("hydration_deadline"))?;
        let remaining_bytes = self
            .limits
            .max_output_bytes
            .saturating_sub(self.output_bytes);
        if self.calls >= self.limits.max_decoder_calls || remaining_bytes == 0 {
            return Err(SourceUnavailable::new("hydration_budget").into());
        }
        self.calls += 1;
        match decoder.decode(expression, remaining.as_secs_f64(), remaining_bytes) {
            Ok((table, size)) => {
                self.output_bytes = self.output_bytes.saturating_add(size);
                Ok(table)
            }
            Err(DecodeFailure::Source(src))
                if src.reason == "decoder_output_limit"
                    && remaining_bytes < decoder.max_output_bytes =>
            {
                Err(SourceUnavailable::new("hydration_budget").into())
            }
            Err(err) => Err(err),
        }
    }

    fn admit(&mut self, rows_len: usize, cols_len: usize) -> Result<(), SourceUnavailable> {
        let next_rows = self
            .rows
            .checked_add(rows_len)
            .ok_or_else(|| SourceUnavailable::new("hydration_budget"))?;
        let added_cells = rows_len
            .checked_mul(cols_len)
            .ok_or_else(|| SourceUnavailable::new("hydration_budget"))?;
        let next_cells = self
            .cells
            .checked_add(added_cells)
            .ok_or_else(|| SourceUnavailable::new("hydration_budget"))?;
        if next_rows > self.limits.max_rows || next_cells > self.limits.max_cells {
            return Err(SourceUnavailable::new("hydration_budget"));
        }
        self.rows = next_rows;
        self.cells = next_cells;
        Ok(())
    }
}

pub struct HydrateRequest<'a> {
    pub source_ast: &'a SourceAst,
    pub output_dir: &'a Path,
    pub decoder: Option<&'a EmbeddedMDecoder>,
    pub limits: HydrationLimits,
    pub excel_inputs: Option<&'a BTreeMap<String, Vec<u8>>>,
    pub json_inputs: Option<&'a BTreeMap<String, Vec<u8>>>,
    pub evaluation_time: Option<DateTime<FixedOffset>>,
}

pub async fn hydrate_powerbi_datasets_async(
    source_ast: SourceAst,
    output_dir: PathBuf,
    decoder: Option<EmbeddedMDecoder>,
    limits: HydrationLimits,
    excel_inputs: Option<BTreeMap<String, Vec<u8>>>,
    json_inputs: Option<BTreeMap<String, Vec<u8>>>,
    evaluation_time: Option<DateTime<FixedOffset>>,
) -> ServiceResult<PowerBIHydration> {
    limits.validate()?;
    tokio::task::spawn_blocking(move || {
        hydrate_powerbi_datasets(&HydrateRequest {
            source_ast: &source_ast,
            output_dir: &output_dir,
            decoder: decoder.as_ref(),
            limits,
            excel_inputs: excel_inputs.as_ref(),
            json_inputs: json_inputs.as_ref(),
            evaluation_time,
        })
    })
    .await
    .map_err(ServiceError::internal)?
}

pub fn hydrate_powerbi_datasets(request: &HydrateRequest<'_>) -> ServiceResult<PowerBIHydration> {
    request.limits.validate()?;
    let mut accounting = Accounting::new(request.limits.clone());
    let empty_excel = BTreeMap::new();
    let has_offline = request.excel_inputs.is_some() || request.json_inputs.is_some();
    let shared_queries = if has_offline {
        collect_shared_queries(request.source_ast)
    } else {
        BTreeMap::new()
    };
    let mut evaluator = if has_offline {
        Some(ExcelQueryEvaluator::new(
            request.excel_inputs.unwrap_or(&empty_excel),
            request.json_inputs,
            EvaluatorConfig {
                deadline: accounting.deadline,
                max_source_bytes: accounting.limits.max_output_bytes,
                max_rows: accounting.limits.max_rows,
                max_cells: accounting.limits.max_cells,
                evaluation_time: request.evaluation_time,
                shared_queries,
            },
        ))
    } else {
        None
    };

    let embedded = evaluator.is_some()
        && request
            .source_ast
            .root
            .attributes
            .get("mode")
            .and_then(Value::as_str)
            == Some("vertipaq");
    let today = request
        .evaluation_time
        .map(|stamp| stamp.to_utc().date_naive().format("%Y-%m-%d").to_string());

    let all_nodes = request.source_ast.root.walk();
    let tables: Vec<&SourceNode> = all_nodes
        .iter()
        .copied()
        .filter(|node| node.origin_tag == "table" && node.kind == NodeKind::Datasource)
        .collect();
    let mut items: Vec<(&SourceNode, Vec<SourceNode>)> = tables
        .iter()
        .map(|&table| {
            (
                table,
                collect_partitions(table, embedded || request.decoder.is_some()),
            )
        })
        .collect();
    if embedded || request.decoder.is_some() {
        items.sort_by_cached_key(|(table, parts)| {
            (
                parts.iter().any(|p| {
                    p.attributes.get("source_kind").and_then(Value::as_str) == Some("calculated")
                }),
                lookup::needs_target(table),
            )
        });
    }

    let mut bound_tables: BTreeMap<String, BoundTable> = BTreeMap::new();
    let mut sources: BTreeMap<String, SourceStatus> = BTreeMap::new();

    for (table, partitions) in items {
        if partitions.is_empty() || sources.contains_key(&table.name) {
            if !partitions.is_empty() {
                sources.insert(
                    table.name.clone(),
                    SourceStatus::unavailable("table_identity_conflict", 0),
                );
                bound_tables.remove(&table.name);
            }
            continue;
        }
        if request.decoder.is_none() && evaluator.is_none() {
            sources.insert(
                table.name.clone(),
                SourceStatus::unavailable("decoder_not_configured", partitions.len()),
            );
            continue;
        }

        let outcome: Result<BoundTable, SourceUnavailable> = (|| {
            let decoded = if (embedded || request.decoder.is_some())
                && partitions.len() == 1
                && partitions[0]
                    .attributes
                    .get("source_kind")
                    .and_then(Value::as_str)
                    == Some("calculated")
            {
                let expression = partition_expression(table, &partitions[0], true)?;
                calculated_partition(
                    table,
                    &expression,
                    &all_nodes,
                    &tables,
                    &bound_tables,
                    &mut accounting,
                    today.as_deref(),
                )?
            } else {
                let mut parts = Vec::with_capacity(partitions.len());
                for partition in &partitions {
                    let expr = partition_expression(table, partition, false)?;
                    let part = decode_expression(
                        &expr,
                        request.decoder,
                        evaluator.as_mut(),
                        &mut accounting,
                    )?;
                    parts.push(part);
                }
                let combined = concatenate(parts)?;
                if embedded {
                    refresh_columns(
                        table,
                        combined,
                        &mut accounting,
                        today.as_deref(),
                        &all_nodes,
                        &bound_tables,
                    )?
                } else {
                    combined
                }
            };
            let mut bound = bind_dataset(table, decoded)?;
            if !embedded && request.decoder.is_some() {
                lookup::derive_available(
                    table,
                    &all_nodes,
                    &bound_tables,
                    &mut bound,
                    &mut accounting,
                )?;
            }
            accounting.admit(bound.rows.len(), bound.columns.len())?;
            Ok(bound)
        })();

        match outcome {
            Ok(bound) => {
                let row_count = bound.rows.len();
                bound_tables.insert(table.name.clone(), bound);
                sources.insert(
                    table.name.clone(),
                    SourceStatus::materialized(row_count, partitions.len()),
                );
            }
            Err(err) => {
                sources.insert(
                    table.name.clone(),
                    SourceStatus::unavailable(err.reason, partitions.len()),
                );
            }
        }
    }

    let mut datasets = BTreeMap::new();
    let mut metadata = BTreeMap::new();
    for (idx, (name, bound)) in bound_tables.iter().enumerate() {
        let (dataset, meta) = write_bound_table(request.output_dir, idx, bound)?;
        datasets.insert(name.clone(), dataset);
        metadata.insert(name.clone(), meta);
    }

    Ok(PowerBIHydration {
        datasets,
        metadata,
        sources,
        decoder_sha256: request.decoder.and_then(|d| d.sha256.clone()),
    })
}

fn decode_expression(
    expression: &str,
    decoder: Option<&EmbeddedMDecoder>,
    evaluator: Option<&mut ExcelQueryEvaluator<'_>>,
    accounting: &mut Accounting,
) -> Result<DecodedTable, SourceUnavailable> {
    if let Some(excel) = evaluator {
        let offline = expression.contains("Excel.Workbook")
            || (excel.json_inputs.is_some()
                && expression.contains("Json.Document")
                && expression.contains("File.Contents"))
            || excel
                .uses_shared_query(expression)
                .map_err(|err| SourceUnavailable::new(err.reason))?;
        if offline {
            if accounting.calls >= accounting.limits.max_decoder_calls {
                return Err(SourceUnavailable::new("hydration_budget"));
            }
            accounting.calls += 1;
            let result = excel
                .evaluate(expression)
                .map_err(|err| SourceUnavailable::new(err.reason))?;
            for row in &result.rows {
                let row_bytes: usize = 2
                    + row.iter().map(Scalar::display_len_estimate).sum::<usize>()
                    + row.len().saturating_sub(1);
                accounting.output_bytes = accounting.output_bytes.saturating_add(row_bytes);
                if accounting.output_bytes > accounting.limits.max_output_bytes {
                    return Err(SourceUnavailable::new("hydration_budget"));
                }
            }
            return Ok(DecodedTable::new(result.columns, result.types, result.rows));
        }
    }
    let Some(decoder) = decoder else {
        return Err(SourceUnavailable::new("decoder_not_configured"));
    };
    accounting
        .decode(decoder, expression)
        .map_err(|err| match err {
            DecodeFailure::Source(src) => src,
            DecodeFailure::Decoder(dec) => SourceUnavailable::new(dec.reason),
        })
}

fn partition_expression(
    table: &SourceNode,
    partition: &SourceNode,
    calculated: bool,
) -> Result<String, SourceUnavailable> {
    let attrs = &partition.attributes;
    if attrs.get("mode").and_then(Value::as_str) != Some("import") {
        return Err(SourceUnavailable::new("partition_mode_unsupported"));
    }
    let expected_kind = if calculated { "calculated" } else { "m" };
    if attrs.get("source_kind").and_then(Value::as_str) != Some(expected_kind) {
        return Err(SourceUnavailable::new("partition_source_unsupported"));
    }
    if attrs.get("table").and_then(Value::as_str) != Some(table.name.as_str()) {
        return Err(SourceUnavailable::new("partition_table_mismatch"));
    }
    let Some(expr) = attrs.get("source_expression").and_then(Value::as_str) else {
        return Err(SourceUnavailable::new("partition_expression_missing"));
    };
    if expr.trim().is_empty() {
        return Err(SourceUnavailable::new("partition_expression_missing"));
    }
    if expr.contains(REDACTED) {
        return Err(SourceUnavailable::new("partition_expression_redacted"));
    }
    Ok(expr.to_owned())
}

fn collect_partitions(table: &SourceNode, embedded: bool) -> Vec<SourceNode> {
    let nodes: Vec<SourceNode> = table
        .children
        .iter()
        .filter(|child| child.origin_tag == "partition")
        .cloned()
        .collect();
    if !nodes.is_empty() || !embedded {
        return nodes;
    }
    let Some(raw_parts) = table
        .raw_payload
        .as_ref()
        .and_then(|map| map.get("partitions"))
        .and_then(Value::as_array)
    else {
        return Vec::new();
    };
    let mut out = Vec::with_capacity(raw_parts.len());
    for (index, part) in raw_parts.iter().enumerate() {
        let Some(part_obj) = part.as_object() else {
            return Vec::new();
        };
        let Some(source_obj) = part_obj.get("source").and_then(Value::as_object) else {
            return Vec::new();
        };
        let expression = match source_obj.get("expression") {
            Some(Value::String(s)) => Value::String(s.clone()),
            Some(Value::Array(items)) => {
                let mut lines = Vec::with_capacity(items.len());
                for item in items {
                    let Some(line) = item.as_str() else {
                        return Vec::new();
                    };
                    lines.push(line);
                }
                Value::String(lines.join("\n"))
            }
            _ => Value::Null,
        };
        let mut attrs = serde_json::Map::new();
        attrs.insert("table".to_owned(), Value::String(table.name.clone()));
        attrs.insert(
            "mode".to_owned(),
            part_obj.get("mode").cloned().unwrap_or(Value::Null),
        );
        attrs.insert(
            "source_kind".to_owned(),
            source_obj.get("type").cloned().unwrap_or(Value::Null),
        );
        attrs.insert("source_expression".to_owned(), expression);
        out.push(SourceNode {
            node_id: format!("{}:partition:{index}", table.node_id),
            kind: NodeKind::Datasource,
            origin_kind: String::new(),
            origin_tag: "partition".to_owned(),
            name: String::new(),
            attributes: attrs,
            raw_payload: None,
            children: Vec::new(),
        });
    }
    out
}

fn collect_shared_queries(source_ast: &SourceAst) -> BTreeMap<String, String> {
    let embedded = source_ast
        .root
        .attributes
        .get("mode")
        .and_then(Value::as_str)
        == Some("vertipaq");
    let mut shared = BTreeMap::new();
    let mut seen = HashSet::new();
    for node in source_ast.root.walk() {
        let expression = if node.origin_tag == "expression"
            && node.attributes.get("kind").and_then(Value::as_str) == Some("m")
        {
            node.attributes
                .get("expression")
                .and_then(Value::as_str)
                .map(str::to_owned)
        } else if node.origin_tag == "table" && node.kind == NodeKind::Datasource {
            let parts = collect_partitions(node, embedded);
            if parts.len() == 1 {
                partition_expression(node, &parts[0], false).ok()
            } else {
                None
            }
        } else {
            continue;
        };
        if !seen.insert(node.name.clone()) {
            shared.remove(&node.name);
        } else if let Some(expr) = expression
            && !expr.trim().is_empty()
            && !expr.contains(REDACTED)
        {
            shared.insert(node.name.clone(), expr);
        }
    }
    shared
}

fn concatenate(mut parts: Vec<DecodedTable>) -> Result<DecodedTable, SourceUnavailable> {
    if parts.is_empty() {
        return Err(SourceUnavailable::new("partition_schema_mismatch"));
    }
    let first = parts.remove(0);
    for part in &parts {
        if part.columns != first.columns || part.types != first.types {
            return Err(SourceUnavailable::new("partition_schema_mismatch"));
        }
    }
    let mut rows = first.rows;
    for part in parts {
        rows.extend(part.rows);
    }
    Ok(DecodedTable::new(first.columns, first.types, rows))
}

fn tmdl_to_decoder_type(tmdl: &str) -> Option<&'static str> {
    match tmdl.to_ascii_lowercase().as_str() {
        "int64" => Some("int64"),
        "string" => Some("text"),
        "boolean" => Some("logical"),
        _ => None,
    }
}

fn bind_dataset(
    table: &SourceNode,
    decoded: DecodedTable,
) -> Result<BoundTable, SourceUnavailable> {
    let position: BTreeMap<&str, usize> = decoded
        .columns
        .iter()
        .enumerate()
        .map(|(i, name)| (name.as_str(), i))
        .collect();
    let calculated: HashSet<String> = table
        .children
        .iter()
        .filter(|node| node.origin_tag == "calculated_column")
        .map(|node| casefold(&node.name))
        .collect();
    let mut physical_cf: HashSet<String> = decoded.columns.iter().map(|n| casefold(n)).collect();
    for node in &table.children {
        if node.origin_tag == "column" {
            physical_cf.insert(casefold(&node.name));
        }
    }
    if calculated.intersection(&physical_cf).next().is_some() {
        return Err(SourceUnavailable::new("field_identity_conflict"));
    }

    let mut bindings: Vec<(String, String)> = Vec::new();
    let mut datetime_columns: BTreeMap<String, String> = BTreeMap::new();
    let mut keys: Vec<String> = Vec::new();

    for node in &table.children {
        if node.origin_tag != "column" || node.kind != NodeKind::Field {
            continue;
        }
        let Some(source_column) = node.attributes.get("source_column").and_then(Value::as_str)
        else {
            return Err(SourceUnavailable::new("source_column_missing"));
        };
        let Some(&pos) = position.get(source_column) else {
            return Err(SourceUnavailable::new("source_column_missing"));
        };
        let tmdl_type = node
            .attributes
            .get("tmdl_data_type")
            .and_then(Value::as_str)
            .unwrap_or("");
        let tmdl_lower = tmdl_type.to_ascii_lowercase();
        let actual = decoded.types[pos].as_str();
        let expected = tmdl_to_decoder_type(&tmdl_lower).or({
            if matches!(actual, "number" | "date" | "datetime" | "datetimezone") {
                match tmdl_lower.as_str() {
                    "double" => Some("number"),
                    "date" => Some("date"),
                    "datetime" => Some("datetime"),
                    _ => None,
                }
            } else {
                None
            }
        });
        let Some(expected) = expected else {
            return Err(SourceUnavailable::new("column_type_unsupported"));
        };
        if matches!(actual, "date" | "datetimezone") && expected == "datetime" {
            datetime_columns.insert(source_column.to_owned(), actual.to_owned());
        } else if actual == "number"
            && expected == "int64"
            && decoded.rows.iter().all(|row| row[pos].is_exact_int64())
        {
        } else if actual != expected {
            return Err(SourceUnavailable::new("column_type_mismatch"));
        }
        bindings.push((node.name.clone(), source_column.to_owned()));
        if node.attributes.get("is_key").and_then(Value::as_bool) == Some(true) {
            keys.push(source_column.to_owned());
        }
    }

    if bindings.is_empty() {
        return Err(SourceUnavailable::new("source_columns_undeclared"));
    }
    let physical_names: Vec<String> = bindings.iter().map(|(_, s)| s.clone()).collect();
    let logical_names: Vec<String> = bindings.iter().map(|(n, _)| n.clone()).collect();
    if physical_names.iter().collect::<HashSet<_>>().len() != physical_names.len()
        || logical_names.iter().collect::<HashSet<_>>().len() != logical_names.len()
    {
        return Err(SourceUnavailable::new("field_identity_conflict"));
    }
    let physical_set: HashSet<&str> = physical_names.iter().map(String::as_str).collect();
    let alias_pairs: Vec<(String, String)> = bindings
        .into_iter()
        .filter(|(name, source)| name != source)
        .collect();
    if alias_pairs
        .iter()
        .any(|(name, _)| physical_set.contains(name.as_str()))
    {
        return Err(SourceUnavailable::new("field_identity_conflict"));
    }

    for key in &keys {
        let pos = position[key.as_str()];
        let mut seen = HashSet::with_capacity(decoded.rows.len());
        for row in &decoded.rows {
            if matches!(row[pos], Scalar::Null) {
                return Err(SourceUnavailable::new("key_violation"));
            }
            let key_str = row[pos]
                .to_key_string()
                .ok_or_else(|| SourceUnavailable::new("key_violation"))?;
            if !seen.insert(key_str) {
                return Err(SourceUnavailable::new("key_violation"));
            }
        }
    }

    let mut columns = physical_names.clone();
    let mut sources = physical_names;
    let mut aliases = BTreeMap::new();
    for (name, source) in alias_pairs {
        aliases.insert(name.clone(), source.clone());
        columns.push(name);
        sources.push(source);
    }

    let mut col_types = Vec::with_capacity(sources.len());
    let mut whole_day_columns = BTreeSet::new();
    for (col_name, source) in columns.iter().zip(&sources) {
        let pos = position[source.as_str()];
        if let Some(original) = datetime_columns.get(source.as_str()) {
            if original == "date" {
                whole_day_columns.insert(col_name.clone());
            }
            col_types.push("datetime".to_owned());
        } else {
            col_types.push(decoded.types[pos].clone());
        }
    }

    let mut rows = Vec::with_capacity(decoded.rows.len());
    for row in &decoded.rows {
        let mut bound_row = Vec::with_capacity(sources.len());
        for source in &sources {
            let pos = position[source.as_str()];
            let cell = &row[pos];
            let converted = match (
                cell,
                datetime_columns.get(source.as_str()).map(String::as_str),
            ) {
                (Scalar::Null, _) => Scalar::Null,
                (Scalar::Date(d), Some("date")) => Scalar::DateTime(d.and_time(NaiveTime::MIN)),
                (Scalar::DateTimeZone(dt), Some("datetimezone")) => {
                    Scalar::DateTime(dt.naive_local())
                }
                (other, _) => other.clone(),
            };
            bound_row.push(converted);
        }
        rows.push(bound_row);
    }

    Ok(BoundTable {
        name: table.name.clone(),
        columns,
        types: col_types,
        rows,
        aliases,
        whole_day_columns,
    })
}

fn calculation_fields(table: &SourceNode) -> Value {
    let Some(raw) = table.raw_payload.as_ref() else {
        return Value::Array(Vec::new());
    };
    let Some(fields_val) = raw.get("columns") else {
        return Value::Array(Vec::new());
    };
    let Some(fields) = fields_val.as_array() else {
        return Value::Null;
    };
    let mut out = Vec::with_capacity(fields.len());
    for field in fields {
        if let Some(obj) = field.as_object() {
            let mut filtered = serde_json::Map::new();
            for key in CALCULATION_FIELD_KEYS {
                if let Some(val) = obj.get(key) {
                    filtered.insert(key.to_owned(), val.clone());
                }
            }
            out.push(Value::Object(filtered));
        } else {
            out.push(Value::Null);
        }
    }
    Value::Array(out)
}

fn refresh_columns(
    table: &SourceNode,
    decoded: DecodedTable,
    accounting: &mut Accounting,
    today: Option<&str>,
    nodes: &[&SourceNode],
    datasets: &BTreeMap<String, BoundTable>,
) -> Result<DecodedTable, SourceUnavailable> {
    let fields = calculation_fields(table);
    if let Some(arr) = fields.as_array()
        && arr.iter().all(|item| {
            item.as_object()
                .is_some_and(|obj| obj.get("type").and_then(Value::as_str) != Some("calculated"))
        })
    {
        return Ok(decoded);
    }
    let req = refresh_plan::ColumnsRequest {
        table: table.name.clone(),
        fields,
        today: today.map(str::to_owned),
        columns: decoded.columns.clone(),
    };
    let step = refresh_plan::plan_columns(&req).map_err(SourceUnavailable::new)?;
    append_columns(step, decoded, accounting, table, nodes, datasets)
}

fn calculated_partition(
    table: &SourceNode,
    expression: &str,
    all_nodes: &[&SourceNode],
    tables: &[&SourceNode],
    datasets: &BTreeMap<String, BoundTable>,
    accounting: &mut Accounting,
    today: Option<&str>,
) -> Result<DecodedTable, SourceUnavailable> {
    let relationships: Vec<Value> = all_nodes
        .iter()
        .filter(|node| node.origin_tag == "relationship")
        .map(|node| {
            let mut obj = serde_json::Map::new();
            for key in CALCULATION_LINK_KEYS {
                obj.insert(
                    key.to_owned(),
                    node.attributes.get(key).cloned().unwrap_or(Value::Null),
                );
            }
            Value::Object(obj)
        })
        .collect();
    let req = refresh_plan::TableRequest {
        table: table.name.clone(),
        expression: expression.to_owned(),
        fields: calculation_fields(table),
        today: today.map(str::to_owned),
        datasets: datasets.keys().cloned().collect(),
        relationships,
        remaining_rows: accounting.limits.max_rows.saturating_sub(accounting.rows) as u64,
        remaining_cells: accounting.limits.max_cells.saturating_sub(accounting.cells) as u64,
    };
    let step = refresh_plan::plan_table(&req).map_err(SourceUnavailable::new)?;
    let types: BTreeMap<String, String> = step
        .bindings
        .iter()
        .map(|b| (b.key.clone(), b.kind.to_owned()))
        .collect();
    let names: BTreeMap<String, String> = step
        .bindings
        .iter()
        .map(|b| (b.key.clone(), b.name.clone()))
        .collect();
    let raw = run_dax_worker(&step, tables, datasets, accounting, &types, None)?;
    let renamed_cols: Vec<String> = raw
        .columns
        .iter()
        .map(|key| names.get(key).cloned().unwrap_or_else(|| key.clone()))
        .collect();
    let decoded = DecodedTable::new(renamed_cols, raw.types, raw.rows);
    match step.next {
        None => Ok(decoded),
        Some(next) => match *next {
            refresh_plan::Outcome::Error(reason) => Err(SourceUnavailable::new(reason)),
            refresh_plan::Outcome::Plan(next_step) => {
                append_columns(next_step, decoded, accounting, table, all_nodes, datasets)
            }
        },
    }
}

fn append_columns(
    step: Option<refresh_plan::Step>,
    mut decoded: DecodedTable,
    accounting: &mut Accounting,
    table: &SourceNode,
    nodes: &[&SourceNode],
    datasets: &BTreeMap<String, BoundTable>,
) -> Result<DecodedTable, SourceUnavailable> {
    let Some(mut step) = step else {
        return Ok(decoded);
    };
    lookup::append(&mut step, &mut decoded, accounting, table, nodes, datasets)?;
    if step.bindings.is_empty() {
        return Ok(decoded);
    }
    let types: BTreeMap<String, String> = step
        .bindings
        .iter()
        .map(|b| (b.key.clone(), b.kind.to_owned()))
        .collect();
    let expected_order: Vec<String> = step.bindings.iter().map(|b| b.key.clone()).collect();
    let computed = run_dax_worker_append(&step, &decoded, accounting, &types, &expected_order)?;
    decoded.columns.extend(computed.columns);
    decoded.types.extend(computed.types);
    for (row, extra) in decoded.rows.iter_mut().zip(computed.rows) {
        row.extend(extra);
    }
    Ok(decoded)
}

fn rows_to_json(rows: &[Vec<Scalar>]) -> Result<Vec<Vec<Value>>, SourceUnavailable> {
    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        let mut items = Vec::with_capacity(row.len());
        for cell in row {
            items.push(
                cell.to_json_value()
                    .map_err(|_| SourceUnavailable::new("calculation_invalid"))?,
            );
        }
        out.push(items);
    }
    Ok(out)
}

fn run_dax_worker_append(
    step: &refresh_plan::Step,
    decoded: &DecodedTable,
    accounting: &mut Accounting,
    types: &BTreeMap<String, String>,
    expected_order: &[String],
) -> Result<DecodedTable, SourceUnavailable> {
    let available = DEFAULT_MAX_OUTPUT_BYTES.min(
        accounting
            .limits
            .max_output_bytes
            .saturating_sub(accounting.output_bytes),
    );
    if available == 0 || accounting.calls >= accounting.limits.max_decoder_calls || types.is_empty()
    {
        return Err(SourceUnavailable::new("hydration_budget"));
    }
    accounting.calls += 1;
    let json_rows = rows_to_json(&decoded.rows)?;
    let (columns, rows) = match step.worker {
        "calculated_columns" => {
            let table = step
                .request
                .get("table")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned();
            let today = step
                .request
                .get("today")
                .and_then(Value::as_str)
                .map(str::to_owned);
            let calculated: Vec<calculated_columns::Calculated> = serde_json::from_value(
                step.request
                    .get("calculated")
                    .cloned()
                    .unwrap_or(Value::Null),
            )
            .map_err(|_| SourceUnavailable::new("calculation_invalid"))?;
            let resp = calculated_columns::compute_typed_with_deadline(
                &calculated_columns::Request {
                    table,
                    columns: decoded.columns.clone(),
                    rows: json_rows,
                    calculated,
                    today,
                },
                accounting.deadline,
            )
            .ok_or_else(|| SourceUnavailable::new("calculation_unsupported"))?;
            (resp.columns, resp.rows)
        }
        "event_columns" => {
            let table = step
                .request
                .get("table")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned();
            let today = step
                .request
                .get("today")
                .and_then(Value::as_str)
                .map(str::to_owned);
            let calculated: Vec<event_columns::Calculation> = serde_json::from_value(
                step.request
                    .get("calculated")
                    .cloned()
                    .unwrap_or(Value::Null),
            )
            .map_err(|_| SourceUnavailable::new("calculation_invalid"))?;
            let resp = event_columns::compute_typed(event_columns::Request {
                table,
                columns: decoded.columns.clone(),
                rows: json_rows,
                calculated,
                today,
            })
            .ok_or_else(|| SourceUnavailable::new("calculation_unsupported"))?;
            (resp.columns, resp.rows)
        }
        _ => return Err(SourceUnavailable::new("calculation_invalid")),
    };
    validate_dax_response(
        columns,
        rows,
        types,
        Some((decoded.rows.len(), expected_order)),
        accounting,
    )
}

fn run_dax_worker(
    step: &refresh_plan::Step,
    tables: &[&SourceNode],
    datasets: &BTreeMap<String, BoundTable>,
    accounting: &mut Accounting,
    types: &BTreeMap<String, String>,
    expected: Option<(usize, &[String])>,
) -> Result<DecodedTable, SourceUnavailable> {
    let available = DEFAULT_MAX_OUTPUT_BYTES.min(
        accounting
            .limits
            .max_output_bytes
            .saturating_sub(accounting.output_bytes),
    );
    if available == 0 || accounting.calls >= accounting.limits.max_decoder_calls || types.is_empty()
    {
        return Err(SourceUnavailable::new("hydration_budget"));
    }
    accounting.calls += 1;
    let (columns, rows) = match step.worker {
        "constructed_table" => {
            let expression = step
                .request
                .get("expression")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned();
            let max_rows = step
                .request
                .get("max_rows")
                .and_then(Value::as_u64)
                .ok_or_else(|| SourceUnavailable::new("calculation_invalid"))?
                as usize;
            let mut fields = HashSet::new();
            for table in tables {
                for node in &table.children {
                    if matches!(node.origin_tag.as_str(), "column" | "measure") {
                        fields.insert((table.name.clone(), node.name.clone()));
                    }
                }
            }
            let resp = constructed_table::compute_typed(&constructed_table::Request {
                expression,
                max_rows,
                fields,
            })
            .ok_or_else(|| SourceUnavailable::new("calculation_unsupported"))?;
            (resp.columns, resp.rows)
        }
        "calendar_table" => {
            let source_name = step
                .source
                .as_deref()
                .ok_or_else(|| SourceUnavailable::new("calculation_dependency_missing"))?;
            let dataset = datasets
                .get(source_name)
                .ok_or_else(|| SourceUnavailable::new("calculation_dependency_missing"))?;
            let expression = step
                .request
                .get("expression")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned();
            let today = step
                .request
                .get("today")
                .and_then(Value::as_str)
                .map(str::to_owned);
            let max_rows = step
                .request
                .get("max_rows")
                .and_then(Value::as_u64)
                .ok_or_else(|| SourceUnavailable::new("calculation_invalid"))?
                as usize;
            let source_rows = rows_to_json(&dataset.rows)?;
            let resp = calendar_table::compute_typed(&calendar_table::Request {
                expression,
                today,
                source: calendar_table::Source {
                    table: source_name.to_owned(),
                    columns: dataset.columns.clone(),
                    rows: source_rows,
                },
                max_rows,
            })
            .ok_or_else(|| SourceUnavailable::new("calculation_unsupported"))?;
            (resp.columns, resp.rows)
        }
        "project_table" => {
            let source_name = step
                .source
                .as_deref()
                .ok_or_else(|| SourceUnavailable::new("calculation_dependency_missing"))?;
            let dataset = datasets
                .get(source_name)
                .ok_or_else(|| SourceUnavailable::new("calculation_dependency_missing"))?;
            let expression = step
                .request
                .get("expression")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned();
            let max_rows = step
                .request
                .get("max_rows")
                .and_then(Value::as_u64)
                .ok_or_else(|| SourceUnavailable::new("calculation_invalid"))?
                as usize;
            let calculated: Vec<project_table::Calculation> = serde_json::from_value(
                step.request
                    .get("calculated")
                    .cloned()
                    .unwrap_or(Value::Null),
            )
            .map_err(|_| SourceUnavailable::new("calculation_invalid"))?;
            let relationship: Option<[String; 2]> = serde_json::from_value(
                step.request
                    .get("relationship")
                    .cloned()
                    .unwrap_or(Value::Null),
            )
            .map_err(|_| SourceUnavailable::new("calculation_invalid"))?;
            let source_rows = rows_to_json(&dataset.rows)?;
            let resp = project_table::compute_typed(project_table::Request {
                expression,
                source: project_table::Source {
                    table: source_name.to_owned(),
                    columns: dataset.columns.clone(),
                    rows: source_rows,
                },
                max_rows,
                calculated,
                relationship,
            })
            .ok_or_else(|| SourceUnavailable::new("calculation_unsupported"))?;
            (resp.columns, resp.rows)
        }
        _ => return Err(SourceUnavailable::new("calculation_invalid")),
    };
    validate_dax_response(columns, rows, types, expected, accounting)
}

fn validate_dax_response(
    columns: Vec<String>,
    rows: Vec<Vec<Value>>,
    types: &BTreeMap<String, String>,
    expected: Option<(usize, &[String])>,
    accounting: &mut Accounting,
) -> Result<DecodedTable, SourceUnavailable> {
    if columns.len() != types.len() || columns.iter().any(|col| !types.contains_key(col)) {
        return Err(SourceUnavailable::new("calculation_invalid"));
    }
    if let Some((expected_rows, expected_order)) = expected
        && (rows.len() != expected_rows || columns.as_slice() != expected_order)
    {
        return Err(SourceUnavailable::new("calculation_invalid"));
    }
    let remaining_rows = accounting.limits.max_rows.saturating_sub(accounting.rows);
    let remaining_cells = accounting.limits.max_cells.saturating_sub(accounting.cells);
    let total_cells = rows
        .len()
        .checked_mul(columns.len())
        .ok_or_else(|| SourceUnavailable::new("hydration_budget"))?;
    if rows.len() > remaining_rows || total_cells > remaining_cells {
        return Err(SourceUnavailable::new("hydration_budget"));
    }
    let kinds: Vec<String> = columns.iter().map(|c| types[c].clone()).collect();
    let mut converted_rows = Vec::with_capacity(rows.len());
    for row in rows {
        if row.len() != columns.len() {
            return Err(SourceUnavailable::new("calculation_invalid"));
        }
        let mut converted = Vec::with_capacity(row.len());
        let mut row_bytes = 2_usize;
        for (kind, value) in kinds.iter().zip(&row) {
            let scalar = dax_scalar(kind, value)?;
            row_bytes = row_bytes
                .saturating_add(scalar.display_len_estimate())
                .saturating_add(1);
            converted.push(scalar);
        }
        accounting.output_bytes = accounting.output_bytes.saturating_add(row_bytes);
        if accounting.output_bytes > accounting.limits.max_output_bytes {
            return Err(SourceUnavailable::new("hydration_budget"));
        }
        converted_rows.push(converted);
    }
    Ok(DecodedTable::new(columns, kinds, converted_rows))
}

fn dax_scalar(kind: &str, value: &Value) -> Result<Scalar, SourceUnavailable> {
    match (kind, value) {
        (_, Value::Null) => Ok(Scalar::Null),
        ("any" | "logical", Value::Bool(b)) => Ok(Scalar::Bool(*b)),
        ("any" | "text", Value::String(s)) => Ok(Scalar::Text(s.clone())),
        ("datetime", Value::String(s)) => parse_iso_timestamp_naive(s)
            .map(Scalar::DateTime)
            .map_err(|_| SourceUnavailable::new("calculation_invalid")),
        ("any" | "int64", Value::Number(n)) => parse_exact_int(n),
        ("number", Value::Number(n)) => parse_number(n),
        _ => Err(SourceUnavailable::new("calculation_invalid")),
    }
}

fn parse_exact_int(number: &Number) -> Result<Scalar, SourceUnavailable> {
    let raw = number.as_str();
    if raw.contains(['.', 'e', 'E']) {
        return Err(SourceUnavailable::new("calculation_invalid"));
    }
    let val = number
        .as_i64()
        .ok_or_else(|| SourceUnavailable::new("calculation_invalid"))?;
    if val.unsigned_abs() > MAX_EXACT_INTEGER as u64 {
        return Err(SourceUnavailable::new("calculation_invalid"));
    }
    Ok(Scalar::Int(val))
}

fn parse_number(number: &Number) -> Result<Scalar, SourceUnavailable> {
    let raw = number.as_str();
    if !raw.contains(['.', 'e', 'E'])
        && let Some(val) = number.as_i64()
        && val.unsigned_abs() <= MAX_EXACT_INTEGER as u64
    {
        return Ok(Scalar::Int(val));
    }
    let val = number
        .as_f64()
        .ok_or_else(|| SourceUnavailable::new("calculation_invalid"))?;
    if !val.is_finite() {
        return Err(SourceUnavailable::new("calculation_invalid"));
    }
    Ok(Scalar::Float(val))
}
