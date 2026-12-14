use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use flate2::write::GzEncoder;
use flate2::{Compression, GzBuilder};
use regex::Regex;
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::fmt::Write as FmtWrite;
use std::io::Write;
use std::sync::OnceLock;

pub enum Fail {
    Oracle {
        class: &'static str,
        message: String,
    },
    Reject(&'static str),
}

pub struct FieldInput {
    pub name: String,
    pub data_type: String,
    pub is_key: bool,
    pub hidden: bool,
    pub description: String,
    pub has_expression: bool,
    pub dax: String,
    pub dax_notes: Vec<String>,
}

pub struct EntityInput {
    pub name: String,
    pub fields: Vec<FieldInput>,
}

pub struct DatasetInput {
    pub columns: Vec<String>,
    pub rows: Vec<Vec<Value>>,
}

pub struct MeasureInput {
    pub name: String,
    pub format_string: String,
    pub hidden: bool,
    pub dax: String,
    pub dax_notes: Vec<String>,
}

pub struct ParameterMeasureInput {
    pub name: String,
    pub default_dax: String,
}

pub struct ParameterDefInput {
    pub name: String,
    pub data_type: String,
    pub is_set: bool,
    pub default_value: Value,
    pub allowed_values: Vec<Value>,
    pub description: String,
}

pub struct RelationshipInput {
    pub name: String,
    pub from_entity: String,
    pub from_fields: Vec<String>,
    pub to_entity: String,
    pub to_fields: Vec<String>,
    pub cardinality: String,
    pub cross_filter: String,
    pub active: bool,
    pub join_key_mode: String,
}

pub fn quote_table(name: &str) -> String {
    format!("'{}'", name.replace('\'', "''"))
}

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    const HEX: &[u8; 16] = b"0123456789abcdef";
    for byte in digest {
        out.push(HEX[(byte >> 4) as usize] as char);
        out.push(HEX[(byte & 0x0f) as usize] as char);
    }
    out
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

pub fn py_repr_str(value: &str, escapes: &HashMap<char, String>) -> String {
    let quote = if value.contains('\'') && !value.contains('"') {
        '"'
    } else {
        '\''
    };
    let mut out = String::with_capacity(value.len() + 2);
    out.push(quote);
    for ch in value.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c == quote => {
                out.push('\\');
                out.push(c);
            }
            c => {
                if let Some(escaped) = escapes.get(&c) {
                    out.push_str(escaped);
                } else if c.is_ascii_control() {
                    let _ = write!(out, "\\x{:02x}", c as u32);
                } else {
                    out.push(c);
                }
            }
        }
    }
    out.push(quote);
    out
}

pub fn py_splitlines(s: &str) -> Vec<&str> {
    if s.is_empty() {
        return Vec::new();
    }
    let mut lines = Vec::new();
    let mut start = 0usize;
    let mut iter = s.char_indices().peekable();
    while let Some((idx, ch)) = iter.next() {
        let sep_len = match ch {
            '\r' => {
                if matches!(iter.peek(), Some((_, '\n'))) {
                    iter.next();
                    2
                } else {
                    1
                }
            }
            '\n' | '\u{0b}' | '\u{0c}' | '\u{1c}' | '\u{1d}' | '\u{1e}' | '\u{85}' | '\u{2028}'
            | '\u{2029}' => ch.len_utf8(),
            _ => 0,
        };
        if sep_len > 0 {
            lines.push(&s[start..idx]);
            start = idx + sep_len;
        }
    }
    if start < s.len() {
        lines.push(&s[start..]);
    }
    lines
}

fn tmdl_type(
    neutral_type: &str,
    escapes: &HashMap<char, String>,
) -> (&'static str, Option<String>) {
    match neutral_type {
        "string" => ("string", None),
        "integer" => ("int64", None),
        "decimal" => ("double", None),
        "boolean" => ("boolean", None),
        "date" | "datetime" => ("dateTime", None),
        "time" => (
            "dateTime",
            Some("tipo fecha/hora neutral mapeado a dateTime de Power BI".to_owned()),
        ),
        "binary" => ("binary", None),
        "variant" | "unknown" => ("variant", None),
        other => (
            "variant",
            Some(format!(
                "tipo neutral sin mapeo TMDL directo: {}",
                py_repr_str(other, escapes)
            )),
        ),
    }
}

fn table_header(entity_name: &str) -> Vec<String> {
    let name = quote_table(entity_name);
    vec![
        format!("table {name}"),
        format!("\tlineageTag: {}", stable_uuid(&["table", entity_name])),
        String::new(),
    ]
}

fn column_block(
    field: &FieldInput,
    entity_name: &str,
    escapes: &HashMap<char, String>,
) -> Result<(Vec<String>, Vec<String>), Fail> {
    let mut notes = Vec::new();
    let neutral_type = field.data_type.as_str();
    if matches!(neutral_type, "unknown" | "variant") {
        return Err(Fail::Oracle {
            class: "ValueError",
            message: format!(
                "Power BI columns do not support {neutral_type} data type: {entity_name}.{}",
                field.name
            ),
        });
    }
    let (mapped_type, note) = tmdl_type(neutral_type, escapes);
    if let Some(ref n) = note {
        notes.push(n.clone());
    }
    let name = quote_table(&field.name);
    let declaration = if field.has_expression {
        notes.extend(field.dax_notes.iter().cloned());
        if field.dax.contains('\n') {
            let body: Vec<String> = field
                .dax
                .split('\n')
                .map(|line| format!("\t\t{line}"))
                .collect();
            format!("\tcolumn {name} = ```\n{}\n\t\t```", body.join("\n"))
        } else {
            format!("\tcolumn {name} = {}", field.dax)
        }
    } else {
        format!("\tcolumn {name}")
    };

    let mut lines = vec![
        declaration,
        format!("\t\tdataType: {mapped_type}"),
        format!("\t\tlineageTag: {}", stable_uuid(&["column", &field.name])),
        "\t\tsummarizeBy: none".to_owned(),
    ];
    if !field.has_expression {
        lines.push(format!("\t\tsourceColumn: {}", field.name));
    }
    if field.hidden {
        lines.push("\t\tisHidden: true".to_owned());
    }
    if let Some(original) = field
        .description
        .strip_prefix("case_sensitive_surrogate_for:")
    {
        let encoded_original =
            serde_json::to_string(original).map_err(|_| Fail::Reject("json_encode_failed"))?;
        lines.push(format!(
            "\t\tannotation PBI_Bridge_CaseOriginal = {encoded_original}"
        ));
    }
    lines.push(String::new());
    if field.is_key {
        lines.push("\t\tisKey: true".to_owned());
        lines.push(String::new());
    }
    if let Some(n) = note {
        lines.push(format!("\t\tannotation PBI_Bridge_Note = {n}"));
        lines.push(String::new());
    }
    Ok((lines, notes))
}

fn gzip_compress_mtime0(raw: &[u8]) -> Result<Vec<u8>, Fail> {
    let mut encoder: GzEncoder<Vec<u8>> = GzBuilder::new()
        .mtime(0)
        .operating_system(255)
        .write(Vec::new(), Compression::best());
    encoder
        .write_all(raw)
        .map_err(|_| Fail::Reject("gzip_write_failed"))?;
    encoder
        .finish()
        .map_err(|_| Fail::Reject("gzip_finish_failed"))
}

fn partition_block(
    entity: &EntityInput,
    dataset: &DatasetInput,
    parameter_definition: Option<&ParameterDefInput>,
) -> Result<Vec<String>, Fail> {
    let name = quote_table(&entity.name);
    let mut records = Vec::with_capacity(dataset.rows.len());
    for row in &dataset.rows {
        if row.len() != dataset.columns.len() {
            return Err(Fail::Reject("invalid_row_width"));
        }
        let mut obj = Map::with_capacity(dataset.columns.len());
        for (col, val) in dataset.columns.iter().zip(row.iter()) {
            obj.insert(col.clone(), val.clone());
        }
        records.push(Value::Object(obj));
    }
    let raw = serde_json::to_string(&records).map_err(|_| Fail::Reject("json_encode_failed"))?;
    let compressed = gzip_compress_mtime0(raw.as_bytes())?;
    let payload = BASE64_STANDARD.encode(compressed);

    let columns = dataset
        .columns
        .iter()
        .map(|c| format!("\"{}\"", c.replace('"', "\"\"")))
        .collect::<Vec<_>>()
        .join(", ");

    let mut physical_types: HashMap<&str, &'static str> = HashMap::new();
    for field in &entity.fields {
        if !field.has_expression {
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

    let direct_empty_parameter = parameter_definition.is_some()
        && dataset.columns.as_slice() == ["Value"]
        && dataset.rows.len() == 1
        && dataset.rows[0].first() == Some(&Value::String(String::new()));

    let mut lines = vec![
        format!("\tpartition {name} = m"),
        "\t\tmode: import".to_owned(),
        "\t\tsource =".to_owned(),
    ];
    if direct_empty_parameter {
        lines.push("\t\t\tlet".to_owned());
        lines.push("\t\t\t\tSource = #table({\"Value\"}, {{\"\"}}),".to_owned());
        lines.push(format!(
            "\t\t\t\tTyped = Table.TransformColumnTypes(Source, {{{transformations}}}, \"en-US\")"
        ));
        lines.push("\t\t\tin".to_owned());
        lines.push("\t\t\t\tTyped".to_owned());
        lines.push(String::new());
    } else {
        lines.push("\t\t\tlet".to_owned());
        lines.push(format!(
            "\t\t\t\tPayload = Binary.FromText(\"{payload}\", BinaryEncoding.Base64),"
        ));
        lines.push(
            "\t\t\t\tRows = Json.Document(Binary.Decompress(Payload, Compression.GZip)),"
                .to_owned(),
        );
        lines.push(format!(
            "\t\t\t\tSource = Table.FromRecords(Rows, {{{columns}}}, MissingField.UseNull),"
        ));
        lines.push(format!(
            "\t\t\t\tTyped = Table.TransformColumnTypes(Source, {{{transformations}}}, \"en-US\")"
        ));
        lines.push("\t\t\tin".to_owned());
        lines.push("\t\t\t\tTyped".to_owned());
        lines.push(String::new());
    }
    Ok(lines)
}

fn measure_block(measure: &MeasureInput) -> (Vec<String>, Vec<String>) {
    let notes = measure.dax_notes.clone();
    let use_block = measure.dax.contains('\n') || measure.dax.chars().count() > 80;
    let name = quote_table(&measure.name);
    let mut lines = Vec::new();
    if use_block {
        lines.push(format!("\tmeasure {name} = ```"));
        for line in py_splitlines(&measure.dax) {
            lines.push(format!("\t\t{line}"));
        }
        lines.push("\t\t```".to_owned());
    } else {
        lines.push(format!("\tmeasure {name} = {}", measure.dax));
    }
    lines.push(format!(
        "\t\tlineageTag: {}",
        stable_uuid(&["measure", &measure.name])
    ));
    if !measure.format_string.is_empty() {
        lines.push(format!("\t\tformatString: {}", measure.format_string));
    }
    if measure.hidden {
        lines.push("\t\tisHidden: true".to_owned());
    }
    if !notes.is_empty() {
        let joined = notes.join("; ").replace('"', "'");
        lines.push(format!("\t\tannotation PBI_Bridge_DaxNote = \"{joined}\""));
    }
    lines.push(String::new());
    (lines, notes)
}

fn parameter_measure_block(parameter: &ParameterMeasureInput) -> Vec<String> {
    let table = quote_table(&format!("_Parameter_{}", parameter.name));
    let name = quote_table(&parameter.name);
    vec![
        format!(
            "\tmeasure {name} = SELECTEDVALUE({table}[Value], {})",
            parameter.default_dax
        ),
        format!(
            "\t\tlineageTag: {}",
            stable_uuid(&["parameter-measure", &parameter.name])
        ),
        "\t\tannotation BI_Bridge_ParameterMeasure = true".to_owned(),
        String::new(),
    ]
}

fn parameter_metadata_block(parameter: &ParameterDefInput) -> Result<Vec<String>, Fail> {
    let mut payload = Map::with_capacity(6);
    payload.insert("name".to_owned(), Value::String(parameter.name.clone()));
    payload.insert(
        "data_type".to_owned(),
        Value::String(parameter.data_type.clone()),
    );
    payload.insert("is_set".to_owned(), Value::Bool(parameter.is_set));
    payload.insert("default_value".to_owned(), parameter.default_value.clone());
    payload.insert(
        "allowed_values".to_owned(),
        Value::Array(parameter.allowed_values.clone()),
    );
    payload.insert(
        "description".to_owned(),
        Value::String(parameter.description.clone()),
    );
    let raw = serde_json::to_string(&Value::Object(payload))
        .map_err(|_| Fail::Reject("json_encode_failed"))?;
    let encoded = BASE64_STANDARD.encode(raw.as_bytes());
    Ok(vec![
        format!("\tannotation BI_Bridge_NeutralParameter = \"{encoded}\""),
        String::new(),
    ])
}

pub fn render_table_tmdl(
    entity: &EntityInput,
    dataset: &DatasetInput,
    measures: &[MeasureInput],
    parameters: &[ParameterMeasureInput],
    parameter_definition: Option<&ParameterDefInput>,
    escapes: &HashMap<char, String>,
) -> Result<(String, Vec<String>), Fail> {
    let mut notes = Vec::new();
    let mut lines = table_header(&entity.name);

    if let Some(param_def) = parameter_definition {
        lines.extend(parameter_metadata_block(param_def)?);
    }

    if entity.fields.is_empty() && measures.is_empty() {
        notes.push(format!(
            "tabla {} sin columnas ni medidas",
            py_repr_str(&entity.name, escapes)
        ));
    }

    let materialized_columns: HashSet<&str> = dataset.columns.iter().map(String::as_str).collect();
    for field in &entity.fields {
        if !field.has_expression && !materialized_columns.contains(field.name.as_str()) {
            notes.push(format!(
                "physical field {}.{} omitted: not present in materialized dataset",
                entity.name, field.name
            ));
            continue;
        }
        let (block, block_notes) = column_block(field, &entity.name, escapes)?;
        lines.extend(block);
        notes.extend(block_notes);
    }

    lines.extend(partition_block(entity, dataset, parameter_definition)?);

    for measure in measures {
        let (block, block_notes) = measure_block(measure);
        lines.extend(block);
        notes.extend(block_notes);
    }

    for parameter in parameters {
        lines.extend(parameter_measure_block(parameter));
    }

    let joined = lines.join("\n");
    let trimmed = joined.trim_end();
    Ok((format!("{trimmed}\n"), notes))
}

fn simple_identifier_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\A[A-Za-z_][A-Za-z0-9_]*\z").expect("valid identifier regex"))
}

fn tmdl_reference_part(name: &str) -> String {
    if simple_identifier_regex().is_match(name) {
        name.to_owned()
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

pub fn render_relationships_tmdl(
    relationships: &[RelationshipInput],
    escapes: &HashMap<char, String>,
) -> Result<(String, Vec<String>), Fail> {
    if let Some(rel) = relationships
        .iter()
        .find(|rel| !matches!(rel.join_key_mode.as_str(), "exact" | "date_part"))
    {
        return Err(Fail::Oracle {
            class: "ValueError",
            message: format!(
                "relationship {}: unsupported join_key_mode {}",
                py_repr_str(&rel.name, escapes),
                py_repr_str(&rel.join_key_mode, escapes)
            ),
        });
    }
    let mut notes = Vec::new();
    let mut lines = Vec::new();
    for rel in relationships {
        if rel.from_fields.is_empty() || rel.to_fields.is_empty() {
            notes.push(format!(
                "relación {} sin columnas: no emitida",
                py_repr_str(&rel.name, escapes)
            ));
            continue;
        }
        if rel.from_fields.len() > 1 || rel.to_fields.len() > 1 {
            notes.push(format!(
                "relación {} con clave compuesta: Power BI TMDL SingleColumnRelationship sólo admite un par; se emitió el primer par",
                py_repr_str(&rel.name, escapes)
            ));
        }
        lines.push(format!("relationship {}", quote_table(&rel.name)));
        match rel.cardinality.as_str() {
            "one_to_many" => {
                lines.push("\tfromCardinality: one".to_owned());
                lines.push("\ttoCardinality: many".to_owned());
            }
            "one_to_one" => {
                lines.push("\tfromCardinality: one".to_owned());
            }
            "many_to_many" => {
                lines.push("\ttoCardinality: many".to_owned());
            }
            "many_to_one" => {}
            other => {
                notes.push(format!(
                    "relación {} cardinalidad {} no reconocida; se usó el default many-to-one de TMDL",
                    py_repr_str(&rel.name, escapes),
                    py_repr_str(other, escapes)
                ));
            }
        }
        match rel.cross_filter.as_str() {
            "both" => {
                lines.push("\tcrossFilteringBehavior: bothDirections".to_owned());
            }
            "single" | "oneDirection" => {}
            other => {
                notes.push(format!(
                    "relación {} cross_filter {} no reconocido; se usó oneDirection por default",
                    py_repr_str(&rel.name, escapes),
                    py_repr_str(other, escapes)
                ));
            }
        }
        if !rel.active {
            lines.push("\tisActive: false".to_owned());
        }
        if rel.join_key_mode == "date_part" {
            lines.push("\tjoinOnDateBehavior: datePartOnly".to_owned());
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
        Ok((String::new(), notes))
    } else {
        let joined = lines.join("\n");
        let trimmed = joined.trim_end();
        Ok((format!("{trimmed}\n"), notes))
    }
}

pub fn render_model_tmdl(
    entity_names: &[String],
    has_relationships: bool,
    extra_table_names: &[String],
    relationship_strategy: &str,
    escapes: &HashMap<char, String>,
) -> Result<(String, Vec<String>), Fail> {
    if !matches!(relationship_strategy, "" | "materialized_federation") {
        return Err(Fail::Oracle {
            class: "ValueError",
            message: format!(
                "unsupported relationship strategy: {}",
                py_repr_str(relationship_strategy, escapes)
            ),
        });
    }
    if !relationship_strategy.is_empty() && has_relationships {
        return Err(Fail::Oracle {
            class: "ValueError",
            message: "relationship strategy cannot coexist with canonical model relationships"
                .to_owned(),
        });
    }
    let mut notes = Vec::new();
    let mut lines = vec![
        "model Model".to_owned(),
        "\tculture: en-US".to_owned(),
        "\tdefaultPowerBIDataSourceVersion: powerBI_V3".to_owned(),
        String::new(),
    ];
    for name in entity_names {
        lines.push(format!("ref table {}", quote_table(name)));
    }
    for name in extra_table_names {
        lines.push(format!("ref table {}", quote_table(name)));
    }
    if !entity_names.is_empty() || !extra_table_names.is_empty() {
        lines.push(String::new());
    }
    if !has_relationships {
        lines.push("\tannotation PBI_Bridge_NoRelationships = true".to_owned());
        if !relationship_strategy.is_empty() {
            lines.push(format!(
                "\tannotation PBI_Bridge_RelationshipStrategy = \"{relationship_strategy}\""
            ));
            notes.push(
                "source joins were materialized into destination datasets; no model relationship emitted"
                    .to_owned(),
            );
        }
        lines.push(String::new());
    }
    let joined = lines.join("\n");
    let trimmed = joined.trim_end();
    Ok((format!("{trimmed}\n"), notes))
}
