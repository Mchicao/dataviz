use crate::conversions::{MONTH_NAME, power_bi_format};
use crate::dax::{Fidelity, Notes, expression_to_dax, formula_to_dax, quote_table};
use crate::layout::laid_out;
use crate::model::{
    Dataset, Entity, ExportError, Expression, Field, JoinKeyMode, Metric, Parameter, SemanticModel,
    decode_nonfinite_marker, py_repr_str, py_splitlines, sanitize_nonfinite_to_null, sha256_hex,
};
use crate::rows::{Row, Rows, write_error};
use base64::Engine;
use base64::engine::general_purpose::{GeneralPurpose, STANDARD as BASE64_STANDARD};
use base64::write::EncoderStringWriter;
use flate2::write::GzEncoder;
use flate2::{Compression, GzBuilder};
use serde::{Serialize, Serializer};
use serde_json::{Map, Value};
use std::borrow::Cow;
use std::collections::HashMap;
use std::io::{self, BufWriter, IntoInnerError, Write};

const TIME_ONLY_DATE: &str = "1899-12-30";

fn tmdl_type(neutral_type: &str) -> (&'static str, Option<String>) {
    match neutral_type {
        "string" => ("string", None),
        "integer" => ("int64", None),
        "decimal" => ("double", None),
        "boolean" => ("boolean", None),
        "date" | "datetime" => ("dateTime", None),
        "time" => (
            "dateTime",
            Some("tipo fecha/hora neutral mapeado a dateTime de Power BI".to_string()),
        ),
        "binary" => ("binary", None),
        "variant" | "unknown" => ("variant", None),
        other => (
            "variant",
            Some(format!(
                "tipo neutral sin mapeo TMDL directo: {}",
                py_repr_str(other)
            )),
        ),
    }
}

pub fn stable_uuid(parts: &[&str]) -> String {
    let joined = parts.join("\x1f");
    let digest = sha256_hex(joined.as_bytes());
    format!(
        "{}-{}-{}-{}-{}",
        &digest[0..8],
        &digest[8..12],
        &digest[12..16],
        &digest[16..20],
        &digest[20..32]
    )
}

fn table_header(entity: &Entity) -> Vec<String> {
    let name = quote_table(&entity.name);
    vec![
        format!("table {name}"),
        format!("\tlineageTag: {}", stable_uuid(&["table", &entity.name])),
        String::new(),
    ]
}

fn expression_is_string(expr: &Expression) -> bool {
    if expr.data_type == "string" {
        return true;
    }
    if expr.kind == "literal" && expr.value.is_string() {
        return true;
    }
    if expr.kind == "binary" && expr.op == "concat" {
        return true;
    }
    if expr.kind == "binary" && expr.op == "add" {
        return expr.children.iter().any(expression_is_string);
    }
    false
}

fn coerce_string_add_to_concat(expr: &Expression, force_root: bool) -> Expression {
    let children: Vec<Expression> = expr
        .children
        .iter()
        .map(|child| coerce_string_add_to_concat(child, false))
        .collect();
    let mut resolved = expr.clone();
    resolved.children = children;
    if resolved.kind == "binary"
        && resolved.op == "add"
        && (force_root || expression_is_string(&resolved))
    {
        resolved.op = "concat".to_string();
    }
    resolved
}

fn written(formula: &Expression, dax: String) -> String {
    if formula.kind == "opaque" {
        dax
    } else {
        laid_out(&dax)
    }
}

fn column_block(field: &Field, entity_name: &str) -> Result<(Vec<String>, Notes), ExportError> {
    let mut notes = Notes::default();
    let neutral_type = field.data_type.as_str();
    if matches!(neutral_type, "unknown" | "variant") {
        return Err(ExportError::value_error(format!(
            "Power BI columns do not support {neutral_type} data type: {entity_name}.{}",
            field.name
        )));
    }
    let (mapped_type, note) = tmdl_type(neutral_type);
    if let Some(ref n) = note {
        notes.texts.push(n.clone());
    }
    let summarize = "none";
    let name = quote_table(&field.name);
    let declaration = if let Some(ref expr) = field.expression {
        let coerced = if neutral_type == "string" {
            coerce_string_add_to_concat(expr, true)
        } else {
            expr.clone()
        };
        let (dax, dax_notes) = formula_to_dax(&coerced, entity_name, "")?;
        let dax = written(expr, dax);
        notes.texts.extend(dax_notes.texts);
        notes.fidelity = dax_notes.fidelity;
        if dax.contains('\n') {
            let body: Vec<String> = dax.split('\n').map(|line| format!("\t\t{line}")).collect();
            format!("\tcolumn {name} = ```\n{}\n\t\t```", body.join("\n"))
        } else {
            format!("\tcolumn {name} = {dax}")
        }
    } else {
        format!("\tcolumn {name}")
    };

    let mut lines = vec![
        declaration,
        format!("\t\tdataType: {mapped_type}"),
        format!("\t\tlineageTag: {}", stable_uuid(&["column", &field.name])),
        format!("\t\tsummarizeBy: {summarize}"),
    ];
    if let Some(expr) = &field.expression
        && expr.kind == "func"
        && matches!(expr.name.as_str(), "date_trunc" | "parse_date")
        && let Some(unit) = expr.children.get(1)
    {
        let format = match unit.value.as_str() {
            Some("month") => "MMM yyyy",
            Some(MONTH_NAME) => "MMMM",
            Some("year") => "yyyy",
            _ => "yyyy-MM-dd",
        };
        lines.push(format!("\t\tformatString: {}", property_text(format)));
    }
    if field.expression.is_none() {
        lines.push(format!("\t\tsourceColumn: {}", field.name));
    }
    if !field.sort_by_column.is_empty() {
        lines.push(format!(
            "\t\tsortByColumn: {}",
            tmdl_reference_part(&field.sort_by_column)
        ));
    }
    if field.hidden {
        lines.push("\t\tisHidden: true".to_string());
    }
    let case_prefix = "case_sensitive_surrogate_for:";
    if let Some(original) = field.description.strip_prefix(case_prefix) {
        let encoded_original = serde_json::to_string(original)
            .map_err(|e| ExportError::invalid(format!("json encode failed: {e}")))?;
        lines.push(format!(
            "\t\tannotation PBI_Bridge_CaseOriginal = {encoded_original}"
        ));
    }
    lines.push(String::new());
    if field.is_key {
        lines.push("\t\tisKey: true".to_string());
        lines.push(String::new());
    }
    if let Some(n) = note {
        lines.push(format!("\t\tannotation PBI_Bridge_Note = {n}"));
        lines.push(String::new());
    }
    Ok((lines, notes))
}

const PART_BYTES: usize = 16 << 20;

type Base64Text = EncoderStringWriter<'static, GeneralPurpose, String>;

struct Payload {
    gzip: BufWriter<GzEncoder<Base64Text>>,
    bytes: usize,
}

impl Payload {
    fn new() -> Self {
        let text = EncoderStringWriter::new(&BASE64_STANDARD);
        let gzip = GzBuilder::new()
            .mtime(0)
            .operating_system(255)
            .write(text, Compression::default());
        Self {
            gzip: BufWriter::with_capacity(1 << 16, gzip),
            bytes: 0,
        }
    }

    fn add(&mut self, record: &[u8]) -> io::Result<()> {
        self.gzip
            .write_all(if self.bytes == 0 { b"[" } else { b"," })?;
        self.bytes += record.len() + 1;
        self.gzip.write_all(record)
    }

    fn finish(mut self) -> io::Result<String> {
        self.gzip
            .write_all(if self.bytes == 0 { b"[]" } else { b"]" })?;
        let gzip = self.gzip.into_inner().map_err(IntoInnerError::into_error)?;
        Ok(gzip.finish()?.into_inner())
    }
}

struct FiniteValue<'a>(&'a Value);

impl Serialize for FiniteValue<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        if decode_nonfinite_marker(self.0).is_some() {
            return serializer.serialize_unit();
        }
        match self.0 {
            Value::Array(items) => serializer.collect_seq(items.iter().map(FiniteValue)),
            Value::Object(map) => {
                serializer.collect_map(map.iter().map(|(key, value)| (key, FiniteValue(value))))
            }
            scalar => scalar.serialize(serializer),
        }
    }
}

fn is_time_of_day(text: &str) -> bool {
    let bytes = text.as_bytes();
    let is_digits = |part: &[u8]| !part.is_empty() && part.iter().all(u8::is_ascii_digit);
    bytes.len() >= 8
        && (0..8).all(|at| match at {
            2 | 5 => bytes[at] == b':',
            _ => bytes[at].is_ascii_digit(),
        })
        && (bytes.len() == 8 || bytes[8] == b'.' && is_digits(&bytes[9..]))
}

struct Cell<'a> {
    value: &'a Value,
    is_moment: bool,
}

impl Serialize for Cell<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self.value {
            Value::String(text) if self.is_moment && is_time_of_day(text) => {
                serializer.collect_str(&format_args!("{TIME_ONLY_DATE}T{text}"))
            }
            value => FiniteValue(value).serialize(serializer),
        }
    }
}

struct RecordRow<'a> {
    columns: &'a [String],
    moments: &'a [bool],
    row: Row<'a>,
}

impl Serialize for RecordRow<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_map(
            self.columns.iter().zip(
                self.row
                    .values()
                    .zip(self.moments)
                    .map(|(value, &is_moment)| Cell { value, is_moment }),
            ),
        )
    }
}

fn write_records(
    entity: &Entity,
    dataset: &Dataset,
    out: &mut dyn Write,
) -> Result<(), ExportError> {
    let moments: Vec<bool> = dataset
        .columns
        .iter()
        .map(|column| {
            entity.fields.iter().any(|field| {
                field.name == *column
                    && field.expression.is_none()
                    && matches!(field.data_type.as_str(), "date" | "datetime" | "time")
            })
        })
        .collect();
    let columns = dataset
        .columns
        .iter()
        .map(|c| format!("\"{}\"", c.replace('"', "\"\"")))
        .collect::<Vec<_>>()
        .join(", ");
    let mut payload = Payload::new();
    let mut record = Vec::new();
    let mut parts = 0;
    let mut failure = None;
    dataset.each_row(None, |row| {
        record.clear();
        let row = RecordRow {
            columns: &dataset.columns,
            moments: &moments,
            row,
        };
        let added = serde_json::to_writer(&mut record, &row)
            .map_err(io::Error::from)
            .and_then(|()| {
                if payload.bytes > 0 && payload.bytes + record.len() > PART_BYTES {
                    let part = std::mem::replace(&mut payload, Payload::new()).finish()?;
                    let opening = if parts == 0 { "\t\t\t\tParts = {" } else { "," };
                    write!(out, "{opening}\n\t\t\t\t\t\"{part}\"")?;
                    parts += 1;
                }
                payload.add(&record)
            });
        failure = added.err();
        failure.is_none()
    })?;
    let written = match failure {
        Some(error) => Err(error),
        None => payload.finish().and_then(|text| {
            if parts == 0 {
                write!(
                    out,
                    "\t\t\t\tPayload = Binary.FromText(\"{text}\", BinaryEncoding.Base64),\n\
                     \t\t\t\tRows = Json.Document(Binary.Decompress(Payload, Compression.GZip)),\n\
                     \t\t\t\tSource = Table.FromRecords(Rows, {{{columns}}}, MissingField.UseNull),\n"
                )
            } else {
                write!(
                    out,
                    ",\n\t\t\t\t\t\"{text}\"\n\t\t\t\t}},\n\
                     \t\t\t\tRead = (part) => Table.FromRecords(Json.Document(Binary.Decompress(Binary.FromText(part, BinaryEncoding.Base64), Compression.GZip)), {{{columns}}}, MissingField.UseNull),\n\
                     \t\t\t\tSource = Table.Combine(List.Transform(Parts, Read), {{{columns}}}),\n"
                )
            }
        }),
    };
    written.map_err(|error| write_error(&error))
}

fn write_partition(
    entity: &Entity,
    dataset: &Dataset,
    parameter_definition: Option<&Parameter>,
    out: &mut dyn Write,
) -> Result<(), ExportError> {
    let name = quote_table(&entity.name);
    let mut physical_types: HashMap<&str, &'static str> = HashMap::new();
    for field in &entity.fields {
        if field.expression.is_none() {
            let mapped = match field.data_type.as_str() {
                "string" => "type text",
                "integer" => "Int64.Type",
                "decimal" => "type number",
                "boolean" => "type logical",
                "date" | "datetime" | "time" => "type datetime",
                "binary" => "type binary",
                _ => "type any",
            };
            physical_types.insert(field.name.as_str(), mapped);
        }
    }

    let transformations = dataset
        .columns
        .iter()
        .map(|col| {
            let escaped = col.replace('"', "\"\"");
            let ty = physical_types
                .get(col.as_str())
                .copied()
                .unwrap_or("type any");
            format!("{{\"{escaped}\", {ty}}}")
        })
        .collect::<Vec<_>>()
        .join(", ");

    let is_empty_parameter = parameter_definition.is_some()
        && dataset.columns.as_slice() == ["Value"]
        && matches!(&dataset.rows, Rows::Held(rows) if matches!(rows.as_slice(), [row] if matches!(row.as_slice(), [Value::String(text)] if text.is_empty())));

    let failed = |error: io::Error| write_error(&error);
    write!(
        out,
        "\tpartition {name} = m\n\t\tmode: import\n\t\tsource =\n\t\t\tlet\n"
    )
    .map_err(failed)?;
    if is_empty_parameter {
        out.write_all(b"\t\t\t\tSource = #table({\"Value\"}, {{\"\"}}),\n")
            .map_err(failed)?;
    } else {
        write_records(entity, dataset, out)?;
    }
    write!(
        out,
        "\t\t\t\tTyped = Table.TransformColumnTypes(Source, {{{transformations}}}, \"en-US\")\n\t\t\tin\n\t\t\t\tTyped"
    )
    .map_err(failed)
}

fn property_text(value: &str) -> Cow<'_, str> {
    if value.contains('"') || value.trim() != value {
        format!("\"{}\"", value.replace('"', "\"\"")).into()
    } else {
        value.into()
    }
}

fn measure_block(measure: &Metric) -> Result<(Vec<String>, Notes), ExportError> {
    let (dax_body, notes) = match &measure.written {
        Some(Ok(dax)) => (dax.clone(), Notes::default()),
        Some(Err(reason)) => {
            let mut notes = Notes::default();
            (notes.blank(reason.clone()), notes)
        }
        None => {
            let (dax, notes) =
                formula_to_dax(&measure.expression, &measure.entity, &measure.window_axis)?;
            (written(&measure.expression, dax), notes)
        }
    };
    let name = quote_table(&measure.name);
    let use_block = dax_body.contains('\n') || dax_body.chars().count() > 80;
    let mut lines = Vec::new();
    if use_block {
        lines.push(format!("\tmeasure {name} = ```"));
        for line in py_splitlines(&dax_body) {
            lines.push(format!("\t\t{line}"));
        }
        lines.push("\t\t```".to_string());
    } else {
        lines.push(format!("\tmeasure {name} = {dax_body}"));
    }
    lines.push(format!(
        "\t\tlineageTag: {}",
        stable_uuid(&["measure", &measure.name])
    ));
    if !measure.format_string.is_empty() {
        let format = power_bi_format(&measure.format_string);
        lines.push(format!("\t\tformatString: {}", property_text(&format)));
    }
    if measure.hidden {
        lines.push("\t\tisHidden: true".to_string());
    }
    if !notes.texts.is_empty() {
        let joined = notes.texts.join("; ").replace('"', "'");
        lines.push(format!("\t\tannotation PBI_Bridge_DaxNote = \"{joined}\""));
    }
    lines.push(String::new());
    Ok((lines, notes))
}

fn parameter_measure_block(parameter: &Parameter) -> Result<Vec<String>, ExportError> {
    let table = quote_table(&format!("_Parameter_{}", parameter.name));
    let name = quote_table(&parameter.name);
    let default = if parameter.default_value.is_array() {
        Value::Null
    } else {
        parameter.default_value.clone()
    };
    let mut literal = Expression {
        kind: "literal".to_string(),
        value: default,
        data_type: match parameter.data_type.as_str() {
            "date" => "date".to_string(),
            "datetime" => "timestamp".to_string(),
            _ => "unknown".to_string(),
        },
        name: String::new(),
        entity: String::new(),
        op: String::new(),
        distinct: false,
        children: Vec::new(),
    };
    if literal.value.is_null() || expression_to_dax(&literal, "").is_err() {
        literal.data_type = "unknown".to_string();
    }
    let (default_dax, _) = expression_to_dax(&literal, "")?;
    Ok(vec![
        format!("\tmeasure {name} = SELECTEDVALUE({table}[Value], {default_dax})"),
        format!(
            "\t\tlineageTag: {}",
            stable_uuid(&["parameter-measure", &parameter.name])
        ),
        "\t\tannotation BI_Bridge_ParameterMeasure = true".to_string(),
        String::new(),
    ])
}

fn parameter_metadata_block(parameter: &Parameter) -> Result<Vec<String>, ExportError> {
    let mut payload = Map::with_capacity(6);
    payload.insert("name".to_string(), Value::String(parameter.name.clone()));
    payload.insert(
        "data_type".to_string(),
        Value::String(parameter.data_type.clone()),
    );
    payload.insert("is_set".to_string(), Value::Bool(parameter.is_set));
    payload.insert(
        "default_value".to_string(),
        sanitize_nonfinite_to_null(&parameter.default_value),
    );
    payload.insert(
        "allowed_values".to_string(),
        Value::Array(
            parameter
                .allowed_values
                .iter()
                .map(sanitize_nonfinite_to_null)
                .collect(),
        ),
    );
    payload.insert(
        "description".to_string(),
        Value::String(parameter.description.clone()),
    );
    let raw = serde_json::to_string(&Value::Object(payload))
        .map_err(|e| ExportError::invalid(format!("parameter metadata json failed: {e}")))?;
    let encoded = BASE64_STANDARD.encode(raw.as_bytes());
    Ok(vec![
        format!("\tannotation BI_Bridge_NeutralParameter = \"{encoded}\""),
        String::new(),
    ])
}

pub struct TableTmdl {
    pub notes: Vec<String>,
    pub inexact: Vec<(String, Fidelity)>,
}

pub fn write_table_tmdl(
    entity: &Entity,
    dataset: &Dataset,
    measures: &[&Metric],
    parameters: &[&Parameter],
    parameter_definition: Option<&Parameter>,
    out: &mut dyn Write,
) -> Result<TableTmdl, ExportError> {
    let mut notes = Vec::new();
    let mut inexact = Vec::new();
    let mut lines = table_header(entity);

    if let Some(param_def) = parameter_definition {
        lines.extend(parameter_metadata_block(param_def)?);
    }

    if entity.fields.is_empty() && measures.is_empty() {
        notes.push(format!(
            "tabla {} sin columnas ni medidas",
            py_repr_str(&entity.name)
        ));
    }

    for field in &entity.fields {
        let (block, block_notes) = column_block(field, &entity.name)?;
        lines.extend(block);
        notes.extend(block_notes.texts);
        inexact.push((field.name.clone(), block_notes.fidelity));
    }

    let failed = |error: io::Error| write_error(&error);
    lines.push(String::new());
    out.write_all(lines.join("\n").as_bytes()).map_err(failed)?;
    write_partition(entity, dataset, parameter_definition, out)?;
    lines.clear();
    lines.push(String::new());

    for measure in measures {
        let (block, block_notes) = measure_block(measure)?;
        lines.extend(block);
        notes.extend(block_notes.texts);
        inexact.push((measure.name.clone(), block_notes.fidelity));
    }

    for parameter in parameters {
        lines.extend(parameter_measure_block(parameter)?);
    }

    inexact.retain(|(_, fidelity)| *fidelity != Fidelity::Exact);
    let joined = lines.join("\n");
    writeln!(out, "{}", joined.trim_end()).map_err(failed)?;
    Ok(TableTmdl { notes, inexact })
}

fn is_simple_identifier(name: &str) -> bool {
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !(first.is_ascii_alphabetic() || first == '_') {
        return false;
    }
    chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn tmdl_reference_part(name: &str) -> String {
    if is_simple_identifier(name) {
        name.to_string()
    } else {
        quote_table(name)
    }
}

fn relationship_reference(entity: &str, field: &str) -> String {
    format!(
        "{}.{}",
        tmdl_reference_part(entity),
        tmdl_reference_part(field)
    )
}

pub fn render_relationships_tmdl(model: &SemanticModel) -> (String, Vec<String>) {
    let mut notes = Vec::new();
    let mut lines = Vec::new();
    for rel in &model.relationships {
        if rel.from_fields.is_empty() || rel.to_fields.is_empty() {
            notes.push(format!(
                "relación {} sin columnas: no emitida",
                py_repr_str(&rel.name)
            ));
            continue;
        }
        if rel.from_fields.len() > 1 || rel.to_fields.len() > 1 {
            notes.push(format!(
                "relación {} con clave compuesta: Power BI TMDL SingleColumnRelationship sólo admite un par; se emitió el primer par",
                py_repr_str(&rel.name)
            ));
        }
        lines.push(format!("relationship {}", quote_table(&rel.name)));
        match rel.cardinality.as_str() {
            "one_to_many" => {
                lines.push("\tfromCardinality: one".to_string());
                lines.push("\ttoCardinality: many".to_string());
            }
            "one_to_one" => {
                lines.push("\tfromCardinality: one".to_string());
            }
            "many_to_many" => {
                lines.push("\ttoCardinality: many".to_string());
            }
            "many_to_one" => {}
            other => {
                notes.push(format!(
                    "relación {} cardinalidad {} no reconocida; se usó el default many-to-one de TMDL",
                    py_repr_str(&rel.name),
                    py_repr_str(other)
                ));
            }
        }
        match rel.cross_filter.as_str() {
            "both" => {
                lines.push("\tcrossFilteringBehavior: bothDirections".to_string());
            }
            "single" | "oneDirection" => {}
            other => {
                notes.push(format!(
                    "relación {} cross_filter {} no reconocido; se usó oneDirection por default",
                    py_repr_str(&rel.name),
                    py_repr_str(other)
                ));
            }
        }
        if !rel.active {
            lines.push("\tisActive: false".to_string());
        }
        if rel.join_key_mode == JoinKeyMode::DatePart {
            lines.push("\tjoinOnDateBehavior: datePartOnly".to_string());
        }
        lines.push(format!(
            "\tfromColumn: {}",
            relationship_reference(&rel.from_entity, &rel.from_fields[0])
        ));
        lines.push(format!(
            "\ttoColumn: {}",
            relationship_reference(&rel.to_entity, &rel.to_fields[0])
        ));
        lines.push(String::new());
    }
    if lines.is_empty() {
        (String::new(), notes)
    } else {
        let joined = lines.join("\n");
        let trimmed = joined.trim_end();
        (format!("{trimmed}\n"), notes)
    }
}

pub fn render_model_tmdl(
    model: &SemanticModel,
    extra_table_names: &[String],
    relationship_strategy: &str,
) -> Result<(String, Vec<String>), ExportError> {
    if !matches!(relationship_strategy, "" | "materialized_federation") {
        return Err(ExportError::value_error(format!(
            "unsupported relationship strategy: {}",
            py_repr_str(relationship_strategy)
        )));
    }
    if !relationship_strategy.is_empty() && !model.relationships.is_empty() {
        return Err(ExportError::value_error(
            "relationship strategy cannot coexist with canonical model relationships",
        ));
    }
    let mut notes = Vec::new();
    let mut lines = vec![
        "model Model".to_string(),
        "\tculture: en-US".to_string(),
        "\tdefaultPowerBIDataSourceVersion: powerBI_V3".to_string(),
        String::new(),
    ];
    for entity in &model.entities {
        lines.push(format!("ref table {}", quote_table(&entity.name)));
    }
    for table_name in extra_table_names {
        lines.push(format!("ref table {}", quote_table(table_name)));
    }
    if !model.entities.is_empty() || !extra_table_names.is_empty() {
        lines.push(String::new());
    }
    if model.relationships.is_empty() {
        lines.push("\tannotation PBI_Bridge_NoRelationships = true".to_string());
        if !relationship_strategy.is_empty() {
            lines.push(format!(
                "\tannotation PBI_Bridge_RelationshipStrategy = \"{relationship_strategy}\""
            ));
            notes.push(
                "source joins were materialized into destination datasets; no model relationship emitted"
                    .to_string(),
            );
        }
        lines.push(String::new());
    }
    let joined = lines.join("\n");
    let trimmed = joined.trim_end();
    Ok((format!("{trimmed}\n"), notes))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_bare_time_is_a_time_of_day() {
        for text in ["00:12:24", "23:59:59.000997"] {
            assert!(is_time_of_day(text), "{text}");
        }
        for text in [
            "",
            "00:12",
            "00:12:24.",
            "00:12:24Z",
            "2024-01-01T00:12:24",
            "00-12-24",
        ] {
            assert!(!is_time_of_day(text), "{text}");
        }
    }
}
