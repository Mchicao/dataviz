use std::path::Path;

use dataviz_pycompat::{scalar_text, strip, truthy};
use dataviz_service_core::{ServiceError, ServiceResult};
use serde_json::{Map, Value, json};

use crate::analyzers::sanitize_artifact_path;
use crate::archive::{ArchiveLimits, ArchiveReader};
use crate::calculation_items::{CalculationGroup, CalculationItems};
use crate::dataset::file_identity;
use crate::paths::{path_name, stem};
use crate::ports::PbixImporter;
use crate::source_ast::{AstResult, POWER_BI, Provenance, SourceAst, SourceNode, stable_node_id};

type Object = Map<String, Value>;

const INVALID_MEMBER: &str = "Power BI model member has an unexpected shape";

pub fn import_pbit(
    reader: &dyn ArchiveReader,
    pbix: &dyn PbixImporter,
    source: &Path,
    workspace_root: &Path,
    limits: ArchiveLimits,
) -> ServiceResult<SourceAst> {
    let unreadable = |_| ServiceError::internal("PBIT archive could not be read");
    let directory = reader
        .directory(source, u64::MAX, u64::MAX)
        .map_err(unreadable)?;
    let mut schemas = directory
        .files()
        .filter(|(_, entry)| entry.name.eq_ignore_ascii_case("DataModelSchema"))
        .map(|(index, _)| index);
    let schema = schemas.next();
    if schemas.next().is_some() {
        return Err(ServiceError::internal(
            "PBIT archive contains duplicate member",
        ));
    }
    let file_name = path_name(source);
    let name = stem(&file_name);
    let mut children = Vec::new();
    let mut metadata = object(json!({"source_name": name}));
    if let Some(index) = schema {
        let raw = reader
            .read(source, index, limits.max_expanded_bytes)
            .map_err(unreadable)?;
        let (text, _) = decode_member(&raw, "DataModelSchema").map_err(ServiceError::internal)?;
        if raw.len().max(text.len()) as u64 > limits.max_expanded_bytes {
            return Err(ServiceError::internal(
                "PBIT archive exceeds expanded size budget",
            ));
        }
        let (model, groups) = schema_node(&text, name).map_err(ServiceError::internal)?;
        if !groups.is_empty() {
            metadata.insert("calculation_groups".into(), groups.into());
        }
        children.push(model);
    }
    if let Some(found) = pbix.read_template_report(source, limits, children.first())? {
        if !found.visual_calculations.is_empty() {
            metadata.insert(
                "visual_calculations".into(),
                found.visual_calculations.into(),
            );
        }
        children.push(found.report);
    }
    let artifact_path = sanitize_artifact_path(source, workspace_root)
        .map_err(|_| ServiceError::internal("artifact path could not be sanitized"))?;
    let (artifact_hash, _) = file_identity(source)?;
    let mut root = SourceNode::power_bi(
        stable_node_id(POWER_BI, &["pbit", name]).map_err(ServiceError::internal)?,
        "document",
        "pbit",
        name,
    );
    root.attributes = object(json!({"format": "pbit"}));
    root.children = children;
    Ok(SourceAst {
        origin_kind: POWER_BI.into(),
        root,
        provenance: Some(Provenance::new(artifact_path, artifact_hash, POWER_BI)),
        metadata,
    })
}

pub(crate) fn object(value: Value) -> Object {
    match value {
        Value::Object(fields) => fields,
        _ => Object::new(),
    }
}

fn json_document(text: &str) -> AstResult<Value> {
    let text = strip(text);
    if text.is_empty() {
        return Ok(json!({}));
    }
    serde_json::from_str(text).map_err(|_| "Invalid JSON in the Power BI template".into())
}

fn items<'a>(fields: &'a Object, key: &str) -> AstResult<&'a [Value]> {
    match fields.get(key) {
        None => Ok(&[]),
        Some(Value::Array(items)) => Ok(items),
        Some(_) => Err(INVALID_MEMBER.into()),
    }
}

fn fields(value: &Value) -> AstResult<&Object> {
    value.as_object().ok_or_else(|| INVALID_MEMBER.into())
}

fn required_text<'a>(fields: &'a Object, key: &str) -> AstResult<&'a str> {
    fields
        .get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| INVALID_MEMBER.into())
}

fn name_or(fields: &Object, default: String) -> AstResult<String> {
    match fields.get("name") {
        None => Ok(default),
        Some(Value::String(name)) => Ok(name.clone()),
        Some(_) => Err(INVALID_MEMBER.into()),
    }
}

fn value_or(fields: &Object, key: &str, default: impl Into<Value>) -> Value {
    fields.get(key).cloned().unwrap_or_else(|| default.into())
}

fn text_or_empty(value: Option<&Value>) -> AstResult<String> {
    match value.filter(|value| truthy(value)) {
        None => Ok(String::new()),
        Some(value) => scalar_text(value).ok_or_else(|| INVALID_MEMBER.into()),
    }
}

pub(crate) fn schema_node(text: &str, name: &str) -> AstResult<(SourceNode, Vec<String>)> {
    let mut model = match json_document(text)? {
        Value::Object(mut document) => document
            .shift_remove("model")
            .unwrap_or(Value::Object(document)),
        _ => json!({}),
    };
    let groups = take_calculation_groups(&mut model);
    Ok((tom_model_node(model, "pbit", name)?, groups))
}

fn formula(value: &Value) -> Option<String> {
    match value {
        Value::Array(lines) => {
            let lines: Option<Vec<&str>> = lines.iter().map(Value::as_str).collect();
            Some(lines?.join("\n"))
        }
        value => value.as_str().map(str::to_owned),
    }
}

fn calculation_group(table: &Object) -> CalculationGroup {
    let listed = |fields: &Value, key: &str| {
        let entries = fields.get(key).and_then(Value::as_array);
        entries.cloned().unwrap_or_default()
    };
    let text = |entry: &Value, key: &str| entry.get(key).and_then(formula);
    let table = Value::Object(table.clone());
    let group = &table["calculationGroup"];
    let selections = [
        "noSelectionExpression",
        "multipleOrEmptySelectionExpression",
    ]
    .iter()
    .filter_map(|key| group.get(key))
    .map(|selection| text(selection, "expression").unwrap_or_default());
    CalculationGroup {
        table: text(&table, "name").unwrap_or_default(),
        columns: listed(&table, "columns")
            .iter()
            .filter_map(|column| Some((text(column, "name")?, text(column, "sourceColumn"))))
            .collect(),
        items: listed(group, "calculationItems")
            .iter()
            .filter_map(|item| Some((text(item, "name")?, text(item, "expression")?)))
            .collect(),
        selections: selections.collect(),
    }
}

fn apply_calculation_items(tables: &mut [Value], groups: Vec<CalculationGroup>) {
    let mut measures: Vec<&mut Object> = tables
        .iter_mut()
        .filter_map(|table| table.get_mut("measures")?.as_array_mut())
        .flatten()
        .filter_map(Value::as_object_mut)
        .collect();
    let names: Vec<String> = measures
        .iter()
        .filter_map(|measure| measure.get("name")?.as_str().map(str::to_owned))
        .collect();
    let items = CalculationItems::new(groups, &names);
    for measure in &mut measures {
        let expression = measure.get("expression").and_then(formula);
        if let Some(inlined) = expression.and_then(|expression| items.inlined(&expression)) {
            measure.insert("expression".into(), inlined.into());
        }
    }
}

fn take_calculation_groups(model: &mut Value) -> Vec<String> {
    let mut names = Vec::new();
    let mut groups = Vec::new();
    if let Some(tables) = model.get_mut("tables").and_then(Value::as_array_mut) {
        tables.retain_mut(|table| {
            let Some(table) = table
                .as_object_mut()
                .filter(|table| table.get("calculationGroup").is_some_and(Value::is_object))
            else {
                return true;
            };
            names.extend(table.get("name").and_then(Value::as_str).map(str::to_owned));
            groups.push(calculation_group(table));
            for part in ["calculationGroup", "columns", "hierarchies", "partitions"] {
                table.shift_remove(part);
            }
            table
                .get("measures")
                .and_then(Value::as_array)
                .is_some_and(|measures| !measures.is_empty())
        });
        if !groups.is_empty() {
            apply_calculation_items(tables, groups);
        }
    }
    names
}

pub fn tom_model_node(model: Value, format: &str, name: &str) -> AstResult<SourceNode> {
    let mut children = Vec::new();
    let raw_payload = match model {
        Value::Object(model) => {
            for (index, table) in items(&model, "tables")?.iter().enumerate() {
                children.push(table_node(fields(table)?, index, format)?);
            }
            for (index, relationship) in items(&model, "relationships")?.iter().enumerate() {
                children.push(relationship_node(fields(relationship)?, index)?);
            }
            for (index, role) in items(&model, "roles")?.iter().enumerate() {
                if let Value::Object(role) = role {
                    children.push(role_node(role, index)?);
                }
            }
            for (index, expression) in items(&model, "expressions")?.iter().enumerate() {
                children.push(expression_node(fields(expression)?, index)?);
            }
            (!model.is_empty()).then_some(model)
        }
        other if truthy(&other) => return Err(INVALID_MEMBER.into()),
        _ => None,
    };
    let mut node = SourceNode::power_bi(
        stable_node_id(POWER_BI, &[format, name, "data_model"])?,
        "datasource",
        "data_model",
        "DataModelSchema",
    );
    node.attributes = object(json!({"format": "tom"}));
    node.children = children;
    node.raw_payload = raw_payload;
    Ok(node)
}

fn table_node(table: &Object, index: usize, format: &str) -> AstResult<SourceNode> {
    let name = name_or(table, format!("table_{index}"))?;
    let mut children = Vec::new();
    for (index, column) in items(table, "columns")?.iter().enumerate() {
        children.push(column_node(&name, fields(column)?, index, format)?);
    }
    for (index, measure) in items(table, "measures")?.iter().enumerate() {
        children.push(measure_node(&name, fields(measure)?, index)?);
    }
    for (index, hierarchy) in items(table, "hierarchies")?.iter().enumerate() {
        children.push(hierarchy_node(&name, fields(hierarchy)?, index)?);
    }
    let mut node = SourceNode::power_bi(
        stable_node_id(POWER_BI, &["pbit_table", &name])?,
        "datasource",
        "table",
        name,
    );
    node.attributes = object(json!({"source": format}));
    node.children = children;
    node.raw_payload = Some(table.clone());
    Ok(node)
}

fn hierarchy_node(table: &str, hierarchy: &Object, index: usize) -> AstResult<SourceNode> {
    let name = required_text(hierarchy, "name")?;
    let levels = hierarchy
        .get("levels")
        .and_then(Value::as_array)
        .ok_or(INVALID_MEMBER)?;
    let mut names = Vec::with_capacity(levels.len());
    let mut columns = Vec::with_capacity(levels.len());
    for level in levels {
        let level = fields(level)?;
        names.push(level.get("name").cloned().ok_or(INVALID_MEMBER)?);
        columns.push(value_or(level, "column", Value::Null));
    }
    let mut node = SourceNode::power_bi(
        stable_node_id(
            POWER_BI,
            &["table", table, "hierarchy", name, &index.to_string()],
        )?,
        "layout_zone",
        "hierarchy",
        name,
    );
    node.attributes = object(json!({"levels": names, "level_columns": columns}));
    node.raw_payload = Some(hierarchy.clone());
    Ok(node)
}

fn data_type_hint(data_type: &str) -> &'static str {
    match strip(data_type).to_lowercase().as_str() {
        "string" => "string",
        "int64" | "int32" => "integer",
        "decimal" | "double" => "decimal",
        "boolean" => "boolean",
        "datetime" => "datetime",
        "date" => "date",
        "time" => "time",
        "binary" => "binary",
        "variant" => "variant",
        _ => "unknown",
    }
}

fn column_node(table: &str, column: &Object, index: usize, format: &str) -> AstResult<SourceNode> {
    let name = name_or(column, format!("col_{index}"))?;
    let data_type = match column.get("dataType") {
        None => "",
        Some(value) => value.as_str().ok_or(INVALID_MEMBER)?,
    };
    let flag = |key: &str| column.get(key).is_some_and(truthy);
    let calculated =
        flag("expression") || column.get("type").is_some_and(|kind| kind == "calculated");
    let mut attributes = object(json!({
        "data_type_hint": data_type_hint(data_type),
        "tmdl_data_type": data_type,
        "summarize_by": value_or(column, "summarizeBy", ""),
        "source_column": value_or(column, "sourceColumn", name.as_str()),
    }));
    for (source, target) in [("isKey", "is_key"), ("isHidden", "is_hidden")] {
        if flag(source) {
            attributes.insert(target.into(), Value::Bool(true));
        }
    }
    let materialized = format == "pbix";
    if materialized {
        attributes.insert("source_column".into(), Value::String(name.clone()));
        if flag("snapshotWholeDays") {
            attributes.insert("snapshot_whole_days".into(), Value::Bool(true));
        }
        if calculated {
            attributes.insert("materialized_calculation".into(), Value::Bool(true));
        }
    }
    let (kind, origin_tag) = if calculated && !materialized {
        ("calculation", "calculated_column")
    } else {
        ("field", "column")
    };
    let mut node = SourceNode::power_bi(
        stable_node_id(POWER_BI, &["pbit_table", table, "column", &name])?,
        kind,
        origin_tag,
        name,
    );
    node.attributes = attributes;
    node.raw_payload = Some(column.clone());
    Ok(node)
}

fn measure_node(table: &str, measure: &Object, index: usize) -> AstResult<SourceNode> {
    let name = name_or(measure, format!("measure_{index}"))?;
    let mut node = SourceNode::power_bi(
        stable_node_id(POWER_BI, &["pbit_table", table, "measure", &name])?,
        "calculation",
        "measure",
        name,
    );
    node.attributes = object(json!({
        "expression": value_or(measure, "expression", ""),
        "format_string": value_or(measure, "formatString", ""),
    }));
    if measure.get("isHidden").is_some_and(truthy) {
        node.attributes
            .insert("is_hidden".into(), Value::Bool(true));
    }
    node.raw_payload = Some(measure.clone());
    Ok(node)
}

fn relationship_cardinality(relationship: &Object) -> AstResult<String> {
    let token = if relationship.contains_key("fromCardinality")
        || relationship.contains_key("toCardinality")
    {
        let side = |key: &str, default: &str| {
            scalar_text(&value_or(relationship, key, default)).ok_or(INVALID_MEMBER)
        };
        format!(
            "{}_to_{}",
            side("fromCardinality", "many")?,
            side("toCardinality", "one")?
        )
    } else {
        match relationship.get("cardinality") {
            None => String::new(),
            Some(Value::String(token)) => token.clone(),
            Some(_) => "unsupported".into(),
        }
    };
    Ok(match token.to_lowercase().as_str() {
        "onetoone" => "one_to_one".into(),
        "onetomany" => "one_to_many".into(),
        "manytoone" => "many_to_one".into(),
        "manytomany" => "many_to_many".into(),
        _ => token,
    })
}

fn relationship_node(relationship: &Object, index: usize) -> AstResult<SourceNode> {
    let from_table = value_or(relationship, "fromTable", "");
    let to_table = value_or(relationship, "toTable", "");
    let default_name = format!(
        "{}_{}_{index}",
        scalar_text(&from_table).ok_or(INVALID_MEMBER)?,
        scalar_text(&to_table).ok_or(INVALID_MEMBER)?,
    );
    let name = name_or(relationship, default_name)?;
    let cross_filter = relationship
        .get("crossFilteringBehavior")
        .and_then(Value::as_str)
        .map_or_else(|| "single".to_owned(), str::to_lowercase);
    let mut attributes = object(json!({
        "from_table": from_table,
        "from_columns": [value_or(relationship, "fromColumn", "")],
        "to_table": to_table,
        "to_columns": [value_or(relationship, "toColumn", "")],
        "cardinality": relationship_cardinality(relationship)?,
        "cross_filter": cross_filter,
        "is_active": value_or(relationship, "isActive", true),
    }));
    match relationship.get("joinOnDateBehavior") {
        None | Some(Value::Null) => {}
        Some(behavior) if behavior == "dateAndTime" => {}
        Some(behavior) if behavior == "datePartOnly" => {
            attributes.insert("join_key_mode".into(), "date_part".into());
        }
        Some(_) => {
            return Err("Unsupported Power BI relationship joinOnDateBehavior".into());
        }
    }
    let mut node = SourceNode::power_bi(
        stable_node_id(POWER_BI, &["pbit_relationship", &name])?,
        "relationship",
        "relationship",
        name,
    );
    node.attributes = attributes;
    node.raw_payload = Some(relationship.clone());
    Ok(node)
}

fn role_node(role: &Object, index: usize) -> AstResult<SourceNode> {
    let mut name = text_or_empty(role.get("name"))?;
    if name.is_empty() {
        name = format!("role_{index}");
    }
    let mut permissions = Vec::new();
    let mut restricts_objects = role.get("objectPermissions") == Some(&Value::Bool(true));
    for permission in items(role, "tablePermissions")? {
        if let Value::Object(permission) = permission {
            restricts_objects |= permission.contains_key("columnPermissions")
                || permission.contains_key("metadataPermission");
            permissions.push(json!({
                "table": text_or_empty(permission.get("name"))?,
                "filter_expression": text_or_empty(permission.get("filterExpression"))?,
            }));
        }
    }
    let mut node = SourceNode::power_bi(
        stable_node_id(POWER_BI, &["security_role", &name])?,
        "filter",
        "security_role",
        name,
    );
    node.attributes = object(json!({
        "model_permission": text_or_empty(role.get("modelPermission"))?,
        "table_permissions": permissions,
        "requires_manual_review": true,
    }));
    if restricts_objects {
        node.attributes
            .insert("object_permissions".into(), Value::Bool(true));
    }
    node.raw_payload = Some(role.clone());
    Ok(node)
}

fn expression_node(expression: &Object, index: usize) -> AstResult<SourceNode> {
    let name = name_or(expression, format!("expr_{index}"))?;
    let mut node = SourceNode::power_bi(
        stable_node_id(POWER_BI, &["pbit_expression", &name])?,
        "parameter",
        "expression",
        name,
    );
    node.attributes = object(json!({
        "expression": value_or(expression, "expression", ""),
        "kind": value_or(expression, "kind", ""),
    }));
    node.raw_payload = Some(expression.clone());
    Ok(node)
}

fn utf16(data: &[u8], big_endian: bool, member: &str) -> AstResult<String> {
    let (pairs, []) = data.as_chunks::<2>() else {
        return Err(format!("{member} is not valid UTF-16"));
    };
    let units = pairs.iter().map(|pair| {
        if big_endian {
            u16::from_be_bytes(*pair)
        } else {
            u16::from_le_bytes(*pair)
        }
    });
    char::decode_utf16(units)
        .collect::<Result<String, _>>()
        .map_err(|_| format!("{member} is not valid UTF-16"))
}

pub(crate) fn decode_member(data: &[u8], member: &str) -> AstResult<(String, &'static str)> {
    if let Some(data) = data.strip_prefix(b"\xff\xfe") {
        return Ok((utf16(data, false, member)?, "utf-16-bom"));
    }
    if let Some(data) = data.strip_prefix(b"\xfe\xff") {
        return Ok((utf16(data, true, member)?, "utf-16-bom"));
    }
    let utf8 = |data: &[u8]| {
        std::str::from_utf8(data)
            .map(str::to_owned)
            .map_err(|_| format!("{member} is not valid UTF-8"))
    };
    if let Some(data) = data.strip_prefix(b"\xef\xbb\xbf") {
        return Ok((utf8(data)?, "utf-8-sig"));
    }
    let head = &data[..data.len().min(2048)];
    let nulls = head.iter().filter(|byte| **byte == 0).count();
    if nulls * 8 > head.len() {
        let even = head.iter().step_by(2).filter(|byte| **byte == 0).count();
        return if nulls - even >= even {
            Ok((utf16(data, false, member)?, "utf-16-le"))
        } else {
            Ok((utf16(data, true, member)?, "utf-16-be"))
        };
    }
    Ok((utf8(data)?, "utf-8"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn members_are_decoded_from_every_supported_encoding() {
        let text = r#"{"sections": []}"#;
        let little: Vec<u8> = text.encode_utf16().flat_map(u16::to_le_bytes).collect();
        let big: Vec<u8> = text.encode_utf16().flat_map(u16::to_be_bytes).collect();
        let with_mark = |mark: &[u8], body: &[u8]| [mark, body].concat();
        for (raw, encoding) in [
            (text.as_bytes().to_vec(), "utf-8"),
            (with_mark(b"\xef\xbb\xbf", text.as_bytes()), "utf-8-sig"),
            (with_mark(b"\xff\xfe", &little), "utf-16-bom"),
            (with_mark(b"\xfe\xff", &big), "utf-16-bom"),
            (little, "utf-16-le"),
            (big, "utf-16-be"),
        ] {
            assert_eq!(
                decode_member(&raw, "Report/Layout").unwrap(),
                (text.to_owned(), encoding)
            );
        }
        let malformed: [(&[u8], &str); 5] = [
            (b"\xff\xfe\x00", "UTF-16"),
            (b"\xff\xfe\x00\xd8", "UTF-16"),
            (b"{\x00}", "UTF-16"),
            (b"\xef\xbb\xbf\xff", "UTF-8"),
            (b"{\xff}", "UTF-8"),
        ];
        for (raw, encoding) in malformed {
            for member in ["DataModelSchema", "Report/Layout"] {
                assert_eq!(
                    decode_member(raw, member).unwrap_err(),
                    format!("{member} is not valid {encoding}")
                );
            }
        }
    }

    #[test]
    fn model_members_keep_their_identity_and_security_roles() {
        let model = json!({
            "tables": [{
                "name": "Sales",
                "columns": [
                    {"name": "Amount", "dataType": "double", "summarizeBy": "sum", "isKey": true},
                    {"name": "Band", "dataType": "string", "type": "calculated", "expression": "1"}
                ],
                "measures": [{"name": "Total", "expression": "SUM(Sales[Amount])", "isHidden": true}],
                "hierarchies": [{"name": "H", "levels": [{"name": "L", "column": "Band"}]}]
            }],
            "relationships": [{
                "fromTable": "Sales", "fromColumn": "Day", "toTable": "Dates", "toColumn": "Date",
                "cardinality": "manyToOne", "crossFilteringBehavior": "bothDirections",
                "joinOnDateBehavior": "datePartOnly"
            }],
            "roles": [{"name": "West", "tablePermissions": [
                {"name": "Sales", "filterExpression": "TRUE()"}
            ]}],
            "expressions": [{"name": "Region", "kind": "m", "expression": "\"West\""}]
        });
        let node = tom_model_node(model, "pbit", "source").unwrap();
        let tags: Vec<_> = node
            .walk()
            .into_iter()
            .map(|node| (node.origin_tag.as_str(), node.name.as_str()))
            .collect();
        assert_eq!(
            tags,
            [
                ("data_model", "DataModelSchema"),
                ("table", "Sales"),
                ("column", "Amount"),
                ("calculated_column", "Band"),
                ("measure", "Total"),
                ("hierarchy", "H"),
                ("relationship", "Sales_Dates_0"),
                ("security_role", "West"),
                ("expression", "Region"),
            ]
        );
        let amount = &node.children[0].children[0];
        assert_eq!(
            Value::Object(amount.attributes.clone()),
            json!({
                "data_type_hint": "decimal",
                "tmdl_data_type": "double",
                "summarize_by": "sum",
                "source_column": "Amount",
                "is_key": true,
            })
        );
        let relationship = &node.children[1].attributes;
        assert_eq!(relationship["cardinality"], "many_to_one");
        assert_eq!(relationship["cross_filter"], "bothdirections");
        assert_eq!(relationship["join_key_mode"], "date_part");
    }

    #[test]
    fn pbix_calculated_columns_are_materialized_fields() {
        let model = json!({"tables": [{
            "name": "Sales",
            "columns": [
                {"name": "Band", "dataType": "string", "expression": "1", "sourceColumn": "raw"},
                {"name": "Day", "dataType": "dateTime", "snapshotWholeDays": true},
            ],
        }]});
        let node = tom_model_node(model, "pbix", "source").unwrap();
        let table = &node.children[0];
        assert_eq!(table.attributes["source"], "pbix");
        let [band, day] = table.children.as_slice() else {
            panic!("two columns expected");
        };
        assert_eq!(
            (band.kind.as_str(), band.origin_tag.as_str()),
            ("field", "column")
        );
        assert_eq!(band.attributes["source_column"], "Band");
        assert_eq!(band.attributes["materialized_calculation"], true);
        assert_eq!(day.attributes["snapshot_whole_days"], true);
    }

    #[test]
    fn calculation_groups_are_left_out_and_named() {
        let measure = json!([{"name": "Picked", "expression": "SELECTEDVALUE(Now[Item])"}]);
        let group = |name: &str| {
            json!({
                "name": name,
                "calculationGroup": {"calculationItems": [{"name": "LY", "expression": "1"}]},
                "columns": [{"name": "Item", "dataType": "string"}],
                "partitions": [{"name": "Items", "source": {"type": "calculationGroup"}}],
            })
        };
        let mut with_measure = group("Now");
        with_measure["measures"] = measure;
        let schema = json!({"model": {"tables": [
            {"name": "Sales", "columns": [{"name": "Region", "dataType": "string"}]},
            group("Time Intelligence"),
            with_measure,
        ]}});
        let (node, groups) = schema_node(&schema.to_string(), "source").unwrap();
        assert_eq!(groups, ["Time Intelligence", "Now"]);
        let tables: Vec<(&str, Vec<&str>)> = node
            .children
            .iter()
            .map(|table| {
                let fields = table.children.iter().map(|field| field.name.as_str());
                (table.name.as_str(), fields.collect())
            })
            .collect();
        assert_eq!(tables, [("Sales", vec!["Region"]), ("Now", vec!["Picked"])]);
    }

    #[test]
    fn a_measure_that_picks_a_calculation_item_carries_its_formula() {
        let chosen = |item: &str| format!("CALCULATE([Total], Time[Period] = \"{item}\")");
        let schema = json!({"model": {"tables": [
            {"name": "Sales", "measures": [
                {"name": "Total", "expression": "SUM(Sales[Amount])"},
                {"name": "Last", "expression": ["", chosen("LY")]},
                {"name": "Other", "expression": chosen("Gone")},
            ]},
            {
                "name": "Time",
                "calculationGroup": {
                    "calculationItems": [{"name": "LY", "expression": ["CALCULATE(", "SELECTEDMEASURE(), Dates[Year] = 1)"]}],
                    "noSelectionExpression": {"expression": "SELECTEDMEASURE()"},
                },
                "columns": [{"name": "Period", "sourceColumn": "Name"}, {"name": "Place", "sourceColumn": "Ordinal"}],
            },
        ]}});
        let (node, groups) = schema_node(&schema.to_string(), "source").unwrap();
        assert_eq!(groups, ["Time"]);
        let formulas: Vec<&Value> = node.children[0]
            .children
            .iter()
            .map(|measure| &measure.attributes["expression"])
            .collect();
        assert_eq!(
            formulas,
            [
                "SUM(Sales[Amount])",
                "\nCALCULATE(\n[Total], Dates[Year] = 1)",
                &chosen("Gone")
            ]
        );
    }

    #[test]
    fn unknown_date_joins_are_rejected() {
        let model = json!({"relationships": [{"joinOnDateBehavior": "other"}]});
        assert!(tom_model_node(model, "pbit", "source").is_err());
    }
}
