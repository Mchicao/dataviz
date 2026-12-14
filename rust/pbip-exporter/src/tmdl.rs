use crate::dax::{expression_to_dax, quote_table};
use crate::model::{
    Dataset, Entity, ExportError, Expression, Field, JoinKeyMode, Metric, Parameter, SemanticModel,
    py_repr_str, py_splitlines, sanitize_nonfinite_to_null, sha256_hex,
};
use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use flate2::write::GzEncoder;
use flate2::{Compression, GzBuilder};
use serde_json::{Map, Value};
use std::collections::{HashMap, HashSet};
use std::io::Write;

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

fn column_block(
    field: &Field,
    entity_name: &str,
) -> Result<(Vec<String>, Vec<String>), ExportError> {
    let mut notes = Vec::new();
    let neutral_type = field.data_type.as_str();
    if matches!(neutral_type, "unknown" | "variant") {
        return Err(ExportError::value_error(format!(
            "Power BI columns do not support {neutral_type} data type: {entity_name}.{}",
            field.name
        )));
    }
    let (mapped_type, note) = tmdl_type(neutral_type);
    if let Some(ref n) = note {
        notes.push(n.clone());
    }
    let summarize = "none";
    let name = quote_table(&field.name);
    let declaration = if let Some(ref expr) = field.expression {
        let coerced = if neutral_type == "string" {
            coerce_string_add_to_concat(expr, true)
        } else {
            expr.clone()
        };
        let (dax, dax_notes) = expression_to_dax(&coerced, entity_name)?;
        notes.extend(dax_notes);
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
    if field.expression.is_none() {
        lines.push(format!("\t\tsourceColumn: {}", field.name));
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

fn gzip_compress_mtime0(raw: &[u8]) -> Result<Vec<u8>, ExportError> {
    let mut encoder: GzEncoder<Vec<u8>> = GzBuilder::new()
        .mtime(0)
        .operating_system(255)
        .write(Vec::new(), Compression::best());
    encoder
        .write_all(raw)
        .map_err(|e| ExportError::invalid(format!("gzip write failed: {e}")))?;
    encoder
        .finish()
        .map_err(|e| ExportError::invalid(format!("gzip finish failed: {e}")))
}

fn partition_block(
    entity: &Entity,
    dataset: &Dataset,
    parameter_definition: Option<&Parameter>,
) -> Result<Vec<String>, ExportError> {
    let name = quote_table(&entity.name);
    let mut records = Vec::with_capacity(dataset.rows.len());
    for row in &dataset.rows {
        let mut obj = Map::with_capacity(dataset.columns.len());
        for col in &dataset.columns {
            let val = row
                .get(col)
                .map(sanitize_nonfinite_to_null)
                .unwrap_or(Value::Null);
            obj.insert(col.clone(), val);
        }
        records.push(Value::Object(obj));
    }
    let raw = serde_json::to_string(&records)
        .map_err(|e| ExportError::invalid(format!("partition json failed: {e}")))?;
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

    let direct_empty_parameter = parameter_definition.is_some()
        && dataset.columns.as_slice() == ["Value"]
        && dataset.rows.len() == 1
        && dataset.rows[0].get("Value") == Some(&Value::String(String::new()));

    let mut lines = vec![
        format!("\tpartition {name} = m"),
        "\t\tmode: import".to_string(),
        "\t\tsource =".to_string(),
    ];
    if direct_empty_parameter {
        lines.push("\t\t\tlet".to_string());
        lines.push("\t\t\t\tSource = #table({\"Value\"}, {{\"\"}}),".to_string());
        lines.push(format!(
            "\t\t\t\tTyped = Table.TransformColumnTypes(Source, {{{transformations}}}, \"en-US\")"
        ));
        lines.push("\t\t\tin".to_string());
        lines.push("\t\t\t\tTyped".to_string());
        lines.push(String::new());
    } else {
        lines.push("\t\t\tlet".to_string());
        lines.push(format!(
            "\t\t\t\tPayload = Binary.FromText(\"{payload}\", BinaryEncoding.Base64),"
        ));
        lines.push(
            "\t\t\t\tRows = Json.Document(Binary.Decompress(Payload, Compression.GZip)),"
                .to_string(),
        );
        lines.push(format!(
            "\t\t\t\tSource = Table.FromRecords(Rows, {{{columns}}}, MissingField.UseNull),"
        ));
        lines.push(format!(
            "\t\t\t\tTyped = Table.TransformColumnTypes(Source, {{{transformations}}}, \"en-US\")"
        ));
        lines.push("\t\t\tin".to_string());
        lines.push("\t\t\t\tTyped".to_string());
        lines.push(String::new());
    }
    Ok(lines)
}

fn measure_block(measure: &Metric) -> Result<(Vec<String>, Vec<String>), ExportError> {
    let (dax_body, notes) = expression_to_dax(&measure.expression, &measure.entity)?;
    let use_block = dax_body.contains('\n') || dax_body.chars().count() > 80;
    let mut lines = Vec::new();
    if use_block {
        lines.push(format!("\tmeasure '{}' = ```", measure.name));
        for line in py_splitlines(&dax_body) {
            lines.push(format!("\t\t{line}"));
        }
        lines.push("\t\t```".to_string());
    } else {
        lines.push(format!("\tmeasure '{}' = {dax_body}", measure.name));
    }
    lines.push(format!(
        "\t\tlineageTag: {}",
        stable_uuid(&["measure", &measure.name])
    ));
    if !measure.format_string.is_empty() {
        lines.push(format!("\t\tformatString: {}", measure.format_string));
    }
    if measure.hidden {
        lines.push("\t\tisHidden: true".to_string());
    }
    if !notes.is_empty() {
        let joined = notes.join("; ").replace('"', "'");
        lines.push(format!("\t\tannotation PBI_Bridge_DaxNote = \"{joined}\""));
    }
    lines.push(String::new());
    Ok((lines, notes))
}

fn parameter_measure_block(parameter: &Parameter) -> Result<Vec<String>, ExportError> {
    let table = quote_table(&format!("_Parameter_{}", parameter.name));
    let default = if parameter.default_value.is_array() {
        Value::Null
    } else {
        parameter.default_value.clone()
    };
    let lit_expr = Expression {
        kind: "literal".to_string(),
        value: default,
        data_type: "unknown".to_string(),
        name: String::new(),
        entity: String::new(),
        op: String::new(),
        distinct: false,
        children: Vec::new(),
    };
    let (default_dax, _) = expression_to_dax(&lit_expr, "")?;
    Ok(vec![
        format!(
            "\tmeasure '{}' = SELECTEDVALUE({table}[Value], {default_dax})",
            parameter.name
        ),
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

pub fn render_table_tmdl(
    entity: &Entity,
    dataset: &Dataset,
    measures: &[&Metric],
    parameters: &[&Parameter],
    parameter_definition: Option<&Parameter>,
) -> Result<(String, Vec<String>), ExportError> {
    let mut notes = Vec::new();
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

    let materialized_columns: HashSet<&str> = dataset.columns.iter().map(String::as_str).collect();
    for field in &entity.fields {
        if field.expression.is_none() && !materialized_columns.contains(field.name.as_str()) {
            notes.push(format!(
                "physical field {}.{} omitted: not present in materialized dataset",
                entity.name, field.name
            ));
            continue;
        }
        let (block, block_notes) = column_block(field, &entity.name)?;
        lines.extend(block);
        notes.extend(block_notes);
    }

    lines.extend(partition_block(entity, dataset, parameter_definition)?);

    for measure in measures {
        let (block, block_notes) = measure_block(measure)?;
        lines.extend(block);
        notes.extend(block_notes);
    }

    for parameter in parameters {
        lines.extend(parameter_measure_block(parameter)?);
    }

    let joined = lines.join("\n");
    let trimmed = joined.trim_end();
    Ok((format!("{trimmed}\n"), notes))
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
