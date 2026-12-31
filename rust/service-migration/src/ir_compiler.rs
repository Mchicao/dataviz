use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use dataviz_powerbi_ir_compiler::{PROTOCOL, run};
use dataviz_pycompat::{casefold, is_printable, parse_float, py_lower, strip};
use dataviz_service_core::{ServiceError, ServiceResult};
use serde_json::{Map, Value, json};

use crate::ports::{DaxBatch, DaxLowering, QualifiedReference};
use crate::pyjson::repr_character;
use crate::source_ast::{POWER_BI, SourceAst, SourceNode};

pub const MODEL_SCHEMA_VERSION: &str = "2.0.0";
const MAX_FORMULA_BYTES: usize = 16_384;
const MAX_NODES: usize = 1_000_000;
const RELEVANT_ATTRIBUTES: [&str; 26] = [
    "neutral_parameter_table",
    "neutral_parameter_measure",
    "tmdl_data_type",
    "expression",
    "is_key",
    "is_hidden",
    "source_column",
    "snapshot_whole_days",
    "summarize_by",
    "format_string",
    "description",
    "from_table",
    "to_table",
    "from_columns",
    "to_columns",
    "cardinality",
    "cross_filter",
    "is_active",
    "join_key_mode",
    "kind",
    "data_type",
    "is_set",
    "default_value",
    "allowed_values",
    "source_kind",
    "source_expression",
];

pub fn compile_powerbi_ast(
    document: &SourceAst,
    dax: &dyn DaxLowering,
) -> ServiceResult<(Value, Vec<String>)> {
    if document.origin_kind != POWER_BI {
        return Err(ServiceError::internal(
            "compile_powerbi_ast expects a power_bi SourceAST",
        ));
    }
    let nodes = document.root.walk();
    if nodes.len() > MAX_NODES {
        return Err(ServiceError::internal(
            "PowerBI IR compiler node budget exceeded.",
        ));
    }
    let request = compiler_request(document, &nodes, dax)?;
    let payload = serde_json::to_vec(&request).map_err(ServiceError::internal)?;
    let response = serde_json::from_slice(&run(&payload)).map_err(ServiceError::internal)?;
    let (model, notes) = compiler_response(response)?;
    verify_invariants(document, &nodes, &model, &notes)?;
    let (mut model, notes) = dax.lower_context(model, notes, model_culture(&document.root))?;
    model["description"] = json!(expected_description(&notes));
    Ok((model, notes))
}

fn model_culture(root: &SourceNode) -> Option<&str> {
    let part = |tag: &str| root.children.iter().find(|node| node.origin_tag == tag);
    match part("data_model") {
        Some(model) => model.raw_payload.as_ref()?.get("culture"),
        None => part("semantic_model")?.attribute("culture"),
    }?
    .as_str()
}

fn compiler_response(response: Value) -> ServiceResult<(Value, Vec<String>)> {
    let Value::Object(mut response) = response else {
        return Err(ServiceError::internal(
            "PowerBI IR compiler response shape is invalid.",
        ));
    };
    let text = |key: &str| response.get(key).and_then(Value::as_str).unwrap_or("");
    if text("protocol") != PROTOCOL {
        return Err(ServiceError::internal(
            "PowerBI IR compiler response protocol mismatch.",
        ));
    }
    if text("status") != "ok" {
        return Err(ServiceError::internal(
            "PowerBI IR compiler rejected the source.",
        ));
    }
    let notes = response
        .shift_remove("notes")
        .map(serde_json::from_value::<Vec<String>>)
        .transpose()
        .map_err(ServiceError::internal)?;
    match (response.shift_remove("model"), notes) {
        (Some(model @ Value::Object(_)), Some(notes)) => Ok((model, notes)),
        _ => Err(ServiceError::internal(
            "PowerBI IR compiler response shape is invalid.",
        )),
    }
}

fn is_entity(node: &SourceNode) -> bool {
    node.kind == "datasource"
        && node.origin_tag == "table"
        && !node.has_truthy("neutral_parameter_table")
}

fn is_measure(node: &SourceNode) -> bool {
    node.kind == "calculation"
        && node.origin_tag == "measure"
        && !node.has_truthy("neutral_parameter_measure")
}

fn joined_lines(value: &Value) -> Option<String> {
    match value {
        Value::String(text) => Some(text.clone()),
        Value::Array(lines) => lines
            .iter()
            .map(Value::as_str)
            .collect::<Option<Vec<_>>>()
            .map(|lines| lines.join("\n")),
        _ => None,
    }
}

fn raw_expression(node: &SourceNode) -> Option<&Value> {
    if node.origin_tag != "calculated_column"
        || !node.attribute("expression").is_none_or(Value::is_null)
    {
        return None;
    }
    node.raw_payload.as_ref()?.get("expression")
}

fn expression_text(node: &SourceNode) -> String {
    raw_expression(node)
        .or_else(|| node.attribute("expression"))
        .and_then(joined_lines)
        .unwrap_or_default()
}

fn data_type(token: Option<&Value>) -> &'static str {
    let Some(token) = token.and_then(Value::as_str) else {
        return "unknown";
    };
    match py_lower(strip(token)).as_str() {
        "string" => "string",
        "integer" | "int64" | "int32" => "integer",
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

fn known_measures(nodes: &[&SourceNode]) -> Option<Vec<(String, String)>> {
    let mut seen = HashSet::new();
    nodes
        .iter()
        .filter(|node| is_measure(node))
        .map(|node| {
            let key = casefold(&node.name);
            seen.insert(key.clone()).then(|| (key, node.name.clone()))
        })
        .collect()
}

fn qualified_references(nodes: &[&SourceNode]) -> Option<Vec<QualifiedReference>> {
    let entities: HashSet<&str> = nodes
        .iter()
        .filter(|node| is_entity(node))
        .map(|node| node.name.as_str())
        .collect();
    let mut seen = HashSet::new();
    let mut references = Vec::new();
    for table in nodes
        .iter()
        .filter(|node| node.origin_tag == "table" && entities.contains(node.name.as_str()))
    {
        let table_key = casefold(&table.name);
        for child in &table.children {
            let reference = match child.origin_tag.as_str() {
                "column" | "calculated_column" => QualifiedReference {
                    table_key: table_key.clone(),
                    name_key: casefold(&child.name),
                    kind: "field_ref",
                    entity: table.name.clone(),
                    name: child.name.clone(),
                    data_type: Some(data_type(child.attribute("tmdl_data_type"))),
                },
                "measure" if !child.has_truthy("neutral_parameter_measure") => QualifiedReference {
                    table_key: table_key.clone(),
                    name_key: casefold(&child.name),
                    kind: "measure_ref",
                    entity: String::new(),
                    name: child.name.clone(),
                    data_type: None,
                },
                _ => continue,
            };
            if !seen.insert((reference.table_key.clone(), reference.name_key.clone())) {
                return None;
            }
            references.push(reference);
        }
    }
    Some(references)
}

fn lowered_proofs(
    nodes: &[&SourceNode],
    dax: &dyn DaxLowering,
) -> ServiceResult<Map<String, Value>> {
    let (Some(measures), Some(references)) = (known_measures(nodes), qualified_references(nodes))
    else {
        return Ok(Map::new());
    };
    let (positions, formulas): (Vec<_>, Vec<_>) = nodes
        .iter()
        .enumerate()
        .filter(|(_, node)| {
            matches!(node.origin_tag.as_str(), "measure" | "calculated_column")
                && !node.has_truthy("neutral_parameter_measure")
        })
        .map(|(position, node)| (position, expression_text(node)))
        .filter(|(_, formula)| formula.len() <= MAX_FORMULA_BYTES)
        .unzip();
    if formulas.is_empty() {
        return Ok(Map::new());
    }
    let lowered = dax.compile_batch(&DaxBatch {
        formulas,
        measures,
        references,
    })?;
    if lowered.len() != positions.len() {
        return Err(ServiceError::internal(
            "DAX lowering returned an unexpected number of expressions",
        ));
    }
    Ok(positions
        .into_iter()
        .zip(lowered)
        .map(|(position, expression)| (position.to_string(), expression.unwrap_or(Value::Null)))
        .collect())
}

#[derive(Default)]
struct CharacterTables {
    fold: Map<String, Value>,
    lower: Map<String, Value>,
    escapes: Map<String, Value>,
    digits: Map<String, Value>,
}

impl CharacterTables {
    fn admit(&mut self, text: &str) {
        for character in text.chars() {
            let printable = is_printable(character);
            if character.is_ascii() && printable {
                continue;
            }
            let key = character.to_string();
            if !character.is_ascii() && !self.fold.contains_key(&key) {
                self.fold.insert(key.clone(), casefold(&key).into());
                self.lower.insert(key.clone(), py_lower(&key).into());
                if let Some(digit) = parse_float(&key).filter(|digit| digit.is_finite()) {
                    self.digits
                        .insert(key.clone(), format!("{digit:.0}").into());
                }
            }
            if !printable {
                self.escapes.insert(key, repr_character(character).into());
            }
        }
    }

    fn admit_value(&mut self, value: &Value) {
        match value {
            Value::String(text) => self.admit(text),
            Value::Array(items) => {
                for item in items {
                    self.admit_value(item);
                }
            }
            Value::Object(fields) => {
                for (key, item) in fields {
                    self.admit(key);
                    self.admit_value(item);
                }
            }
            _ => {}
        }
    }
}

fn compiler_request(
    document: &SourceAst,
    nodes: &[&SourceNode],
    dax: &dyn DaxLowering,
) -> ServiceResult<Value> {
    let mut characters = CharacterTables::default();
    let lowered = lowered_proofs(nodes, dax)?;
    for expression in lowered.values() {
        characters.admit_value(expression);
    }
    let positions: HashMap<&str, usize> = nodes
        .iter()
        .enumerate()
        .map(|(position, node)| (node.node_id.as_str(), position))
        .collect();
    if positions.len() != nodes.len() {
        return Err(ServiceError::internal(
            "PowerBI IR compiler source tree is unsupported.",
        ));
    }
    let mut serialized = Vec::with_capacity(nodes.len());
    for node in nodes {
        characters.admit(&node.name);
        characters.admit(&node.origin_tag);
        let attributes: Map<String, Value> = RELEVANT_ATTRIBUTES
            .iter()
            .filter_map(|key| {
                node.attribute(key)
                    .map(|value| ((*key).to_owned(), value.clone()))
            })
            .collect();
        attributes
            .values()
            .for_each(|value| characters.admit_value(value));
        let raw = raw_expression(node).filter(|value| joined_lines(value).is_some());
        if let Some(raw) = raw {
            characters.admit_value(raw);
        }
        let children: Vec<_> = node
            .children
            .iter()
            .filter_map(|child| positions.get(child.node_id.as_str()))
            .collect();
        serialized.push(json!({
            "k": node.kind,
            "t": node.origin_tag,
            "n": node.name,
            "a": attributes,
            "re": raw,
            "c": children,
        }));
    }
    Ok(json!({
        "protocol": PROTOCOL,
        "model_schema_version": MODEL_SCHEMA_VERSION,
        "root_name": document.root.name,
        "nodes": serialized,
        "lowered": lowered,
        "fold": characters.fold,
        "lower": characters.lower,
        "escapes": characters.escapes,
        "digits": characters.digits,
    }))
}

fn expected_description(notes: &[String]) -> String {
    const SUMMARY: &str = "Compiled from Power BI Source AST (best-effort).";
    if notes.is_empty() {
        return SUMMARY.into();
    }
    format!("{SUMMARY} Approximations:\n - {}", notes.join("\n - "))
}

pub(crate) fn items<'a>(value: &'a Value, key: &str) -> &'a [Value] {
    value
        .get(key)
        .and_then(Value::as_array)
        .map_or(&[], Vec::as_slice)
}

pub(crate) fn text<'a>(value: &'a Value, key: &str) -> &'a str {
    value.get(key).and_then(Value::as_str).unwrap_or("")
}

fn ensure(condition: bool, message: &'static str) -> ServiceResult<()> {
    if condition {
        Ok(())
    } else {
        Err(ServiceError::internal(message))
    }
}

fn verify_invariants(
    document: &SourceAst,
    nodes: &[&SourceNode],
    model: &Value,
    notes: &[String],
) -> ServiceResult<()> {
    ensure(
        text(model, "schema_version") == MODEL_SCHEMA_VERSION,
        "PowerBI IR compiler schema version mismatch.",
    )?;
    let name = match document.root.name.as_str() {
        "" => "powerbi_model",
        name => name,
    };
    ensure(
        text(model, "name") == name,
        "PowerBI IR compiler model name mismatch.",
    )?;
    ensure(
        items(model, "filters").is_empty() && items(model, "rls_intents").is_empty(),
        "PowerBI IR compiler unexpected filters or RLS intents.",
    )?;
    ensure(
        text(model, "description") == expected_description(notes),
        "PowerBI IR compiler description disagrees with notes.",
    )?;

    let mut columns: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
    let mut entities = Vec::new();
    for node in nodes.iter().filter(|node| is_entity(node)) {
        entities.push(node.name.as_str());
        columns.entry(node.name.as_str()).or_default().extend(
            node.children
                .iter()
                .filter(|child| {
                    matches!(child.kind.as_str(), "field" | "calculation")
                        && matches!(child.origin_tag.as_str(), "column" | "calculated_column")
                })
                .map(|child| child.name.as_str()),
        );
    }
    ensure(
        items(model, "entities")
            .iter()
            .map(|entity| text(entity, "name"))
            .eq(entities.iter().copied()),
        "PowerBI IR compiler entity identities disagree.",
    )?;
    for entity in items(model, "entities") {
        let fields: BTreeSet<_> = items(entity, "fields")
            .iter()
            .map(|field| text(field, "name"))
            .collect();
        ensure(
            columns.get(text(entity, "name")) == Some(&fields),
            "PowerBI IR compiler field identities disagree.",
        )?;
    }
    let measures: HashSet<&str> = nodes
        .iter()
        .filter(|node| is_measure(node))
        .map(|node| node.name.as_str())
        .collect();
    ensure(
        items(model, "metrics").iter().all(|metric| {
            let name = text(metric, "name");
            measures.contains(name) || columns.values().any(|fields| fields.contains(name))
        }),
        "PowerBI IR compiler metric identity disagrees.",
    )?;
    verify_relationships(nodes, model, &columns)?;
    let parameters: HashSet<&str> = nodes
        .iter()
        .filter(|node| node.kind == "parameter")
        .map(|node| node.name.as_str())
        .collect();
    ensure(
        items(model, "parameters")
            .iter()
            .all(|parameter| parameters.contains(text(parameter, "name"))),
        "PowerBI IR compiler parameter identity disagrees.",
    )
}

fn join_key_mode(value: Option<&Value>) -> &str {
    value.and_then(Value::as_str).unwrap_or("exact")
}

fn verify_relationships(
    nodes: &[&SourceNode],
    model: &Value,
    entities: &BTreeMap<&str, BTreeSet<&str>>,
) -> ServiceResult<()> {
    let declared: HashMap<&str, &str> = nodes
        .iter()
        .filter(|node| node.kind == "relationship" && node.origin_tag == "relationship")
        .map(|node| {
            (
                node.name.as_str(),
                join_key_mode(node.attribute("join_key_mode")),
            )
        })
        .collect();
    for relationship in items(model, "relationships") {
        let name = text(relationship, "name");
        let mode = join_key_mode(relationship.get("join_key_mode"));
        ensure(
            declared
                .get(name)
                .is_some_and(|known| *known == mode || relationship["active"] == false)
                && entities.contains_key(text(relationship, "from_entity"))
                && entities.contains_key(text(relationship, "to_entity")),
            "PowerBI IR compiler relationship identity disagrees.",
        )?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;
    use crate::pbit::tom_model_node;

    #[derive(Default)]
    struct RecordingDax {
        formulas: Mutex<Vec<String>>,
        contexts: Mutex<Vec<Option<String>>>,
    }

    impl DaxLowering for RecordingDax {
        fn compile_batch(&self, batch: &DaxBatch) -> ServiceResult<Vec<Option<Value>>> {
            *self.formulas.lock().unwrap() = batch.formulas.clone();
            Ok(vec![None; batch.formulas.len()])
        }

        fn lower_context(
            &self,
            model: Value,
            notes: Vec<String>,
            culture: Option<&str>,
        ) -> ServiceResult<(Value, Vec<String>)> {
            self.contexts
                .lock()
                .unwrap()
                .push(culture.map(str::to_owned));
            Ok((model, notes))
        }
    }

    fn measures_document(measures: &[(&str, &str)]) -> SourceAst {
        let measures: Vec<_> = measures
            .iter()
            .map(|(name, formula)| json!({"name": name, "expression": ["SUM(", formula, ")"]}))
            .collect();
        let model = json!({"tables": [{
            "name": "Sales",
            "columns": [{"name": "Amount", "dataType": "double", "summarizeBy": "none"}],
            "measures": measures
        }]});
        let mut root = SourceNode::power_bi("sn_root".into(), "document", "pbit", "source");
        root.children = vec![tom_model_node(model, "pbit", "source").unwrap()];
        SourceAst {
            origin_kind: POWER_BI.into(),
            root,
            provenance: None,
            metadata: Map::new(),
        }
    }

    fn document(measure: &str) -> SourceAst {
        measures_document(&[("Total", measure)])
    }

    fn vertipaq(mut document: SourceAst) -> SourceAst {
        document
            .root
            .attributes
            .insert("mode".into(), "vertipaq".into());
        document
    }

    struct ResolvingDax;

    impl DaxLowering for ResolvingDax {
        fn compile_batch(&self, batch: &DaxBatch) -> ServiceResult<Vec<Option<Value>>> {
            Ok(vec![None; batch.formulas.len()])
        }

        fn lower_context(
            &self,
            mut model: Value,
            notes: Vec<String>,
            _: Option<&str>,
        ) -> ServiceResult<(Value, Vec<String>)> {
            if let Some(metrics) = model["metrics"].as_array_mut() {
                for metric in metrics {
                    if text(metric, "name") == "Total" {
                        metric["expression"] = json!({"kind":"agg","name":"sum","entity":"",
                            "value":null,"data_type":"unknown","op":"","distinct":false,"children":[]});
                    }
                }
            }
            Ok((
                model,
                notes
                    .into_iter()
                    .filter(|note| !note.starts_with("measure 'Total':"))
                    .collect(),
            ))
        }
    }

    #[test]
    fn model_keeps_the_declared_tables_and_measures() {
        let dax = RecordingDax::default();
        let (model, notes) = compile_powerbi_ast(&document("Sales[Amount]"), &dax).unwrap();
        assert_eq!(*dax.formulas.lock().unwrap(), ["SUM(\nSales[Amount]\n)"]);
        assert_eq!(text(&model, "name"), "source");
        assert_eq!(text(&model["entities"][0], "name"), "Sales");
        assert_eq!(text(&model["metrics"][0], "name"), "Total");
        assert_eq!(
            notes,
            [
                "measure 'Total': its DAX formula could not be converted, so visuals that use it show no data"
            ]
        );
        assert_eq!(
            text(&model, "description"),
            "Compiled from Power BI Source AST (best-effort). Approximations:\n - measure 'Total': its DAX formula could not be converted, so visuals that use it show no data"
        );
        assert_eq!(*dax.contexts.lock().unwrap(), [None]);
    }

    #[test]
    fn date_links_join_by_day_or_stay_inactive() {
        let compiled = |day: Value| {
            let model = json!({
                "tables": [
                    {"name": "Sales", "columns": [day]},
                    {"name": "Dates", "columns": [{"name": "Date"}]},
                ],
                "relationships": [{
                    "name": "r", "fromTable": "Sales", "fromColumn": "Day",
                    "toTable": "Dates", "toColumn": "Date",
                    "joinOnDateBehavior": "datePartOnly",
                }],
            });
            let mut ast = document("1");
            ast.root.children = vec![tom_model_node(model, "pbit", "source").unwrap()];
            let (model, notes) = compile_powerbi_ast(&ast, &RecordingDax::default()).unwrap();
            let kind = model["entities"][1]["fields"][0]["data_type"].clone();
            (model["relationships"][0].clone(), kind, notes)
        };
        let (link, kind, notes) = compiled(json!({"name": "Day", "dataType": "dateTime"}));
        assert_eq!(
            (&link["active"], &link["join_key_mode"]),
            (&json!(true), &json!("date_part"))
        );
        assert_eq!(kind, "datetime");
        assert!(notes.is_empty());

        let (link, _, notes) = compiled(json!({"name": "Day", "dataType": "string"}));
        assert_eq!(link["active"], false);
        assert!(link.get("join_key_mode").is_none());
        assert_eq!(
            notes,
            ["relationship 'r': its dates cannot be matched by day, so it is not applied"]
        );
    }

    #[test]
    fn lowered_measures_leave_the_model_description() {
        let document = vertipaq(measures_document(&[
            ("Total", "Sales[Amount]"),
            ("Other", "Sales[Amount]"),
        ]));
        let (model, notes) = compile_powerbi_ast(&document, &ResolvingDax).unwrap();
        assert_eq!(
            notes,
            [
                "measure 'Other': its DAX formula could not be converted, so visuals that use it show no data"
            ]
        );
        assert_eq!(
            text(&model, "description"),
            "Compiled from Power BI Source AST (best-effort). Approximations:\n - measure 'Other': its DAX formula could not be converted, so visuals that use it show no data"
        );
        assert_eq!(text(&model["metrics"][0]["expression"], "kind"), "agg");
        assert_eq!(text(&model["metrics"][1]["expression"], "kind"), "opaque");
    }

    #[test]
    fn a_fully_lowered_model_lists_no_approximations() {
        let document = vertipaq(document("Sales[Amount]"));
        let (model, notes) = compile_powerbi_ast(&document, &ResolvingDax).unwrap();
        assert!(notes.is_empty());
        assert_eq!(
            text(&model, "description"),
            "Compiled from Power BI Source AST (best-effort)."
        );
    }

    #[test]
    fn decoded_models_are_lowered_with_their_filter_context() {
        let dax = RecordingDax::default();
        let mut document = document("Sales[Amount]");
        document
            .root
            .attributes
            .insert("mode".into(), "vertipaq".into());
        compile_powerbi_ast(&document, &dax).unwrap();
        document.root.children[0]
            .raw_payload
            .as_mut()
            .unwrap()
            .insert("culture".into(), "en-US".into());
        compile_powerbi_ast(&document, &dax).unwrap();
        assert_eq!(
            *dax.contexts.lock().unwrap(),
            [None, Some("en-US".to_owned())]
        );
    }

    #[test]
    fn oversized_formulas_are_not_sent_for_lowering() {
        let dax = RecordingDax::default();
        compile_powerbi_ast(&document(&"x".repeat(MAX_FORMULA_BYTES)), &dax).unwrap();
        assert!(dax.formulas.lock().unwrap().is_empty());
    }

    #[test]
    fn character_tables_cover_only_special_characters() {
        let mut characters = CharacterTables::default();
        characters.admit("aß٣\n²");
        assert_eq!(
            Value::Object(characters.fold),
            json!({"ß": "ss", "٣": "٣", "²": "²"})
        );
        assert_eq!(Value::Object(characters.digits), json!({"٣": "3"}));
        assert_eq!(Value::Object(characters.escapes), json!({"\n": "\\n"}));
    }
}
