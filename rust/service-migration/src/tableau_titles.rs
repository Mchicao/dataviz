use std::collections::BTreeMap;

use serde_json::Value;

use crate::ir_compiler::{items, text};
use crate::source_ast::SourceAst;

const MAX_TITLE: usize = 120;
const TITLED_KINDS: [&str; 3] = ["field", "calculation", "parameter"];

#[derive(Default)]
pub(crate) struct FieldTitles {
    titles: BTreeMap<String, String>,
    datasources: Vec<String>,
}

impl FieldTitles {
    pub(crate) fn read(source_ast: &SourceAst) -> Self {
        let mut found = Self::default();
        for node in source_ast.root.walk() {
            if node.kind == "datasource" {
                found.datasources.push(format!("{}.", node.name));
                continue;
            }
            let title = node
                .attribute("caption")
                .and_then(Value::as_str)
                .unwrap_or_default();
            if !title.is_empty() && TITLED_KINDS.contains(&node.kind.as_str()) {
                found
                    .titles
                    .entry(bare(&node.name).to_owned())
                    .or_insert_with(|| title.to_owned());
            }
        }
        found
    }

    pub(crate) fn described(semantic_model: &Value) -> Self {
        let mut found = Self::default();
        let entities = items(semantic_model, "entities");
        found.datasources = entities
            .iter()
            .map(|entity| format!("{}.", text(entity, "name")))
            .collect();
        let fields = entities.iter().flat_map(|entity| items(entity, "fields"));
        for field in fields.chain(items(semantic_model, "metrics")) {
            let (name, title) = (text(field, "name"), text(field, "description").trim());
            if name.starts_with("Calculation_") && (1..=MAX_TITLE).contains(&title.chars().count())
            {
                found.titles.insert(name.to_owned(), title.to_owned());
            }
        }
        found
    }

    pub(crate) fn field(&self, name: &str) -> String {
        let name = self
            .datasources
            .iter()
            .find_map(|datasource| name.strip_prefix(datasource.as_str()))
            .unwrap_or(name);
        self.titles
            .get(bare(name))
            .map_or(name, String::as_str)
            .to_owned()
    }

    pub(crate) fn reference(&self, name: &str) -> String {
        if !name.starts_with('[') {
            return name.to_owned();
        }
        let column = bare(name.rsplit_once("].[").map_or(name, |(_, column)| column));
        if self.titles.contains_key(column) {
            return self.field(column);
        }
        let mut parts: Vec<_> = column.split(':').collect();
        if parts.len() > 3
            && parts
                .last()
                .is_some_and(|part| part.bytes().all(|byte| byte.is_ascii_digit()))
        {
            parts.pop();
        }
        match parts.as_slice() {
            ["", virtual_field] => (*virtual_field).to_owned(),
            [_, base @ .., _] if !base.is_empty() => self.field(&base.join(":")),
            _ => self.field(column),
        }
    }
}

fn bare(name: &str) -> &str {
    name.trim_matches(['[', ']'])
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn notices_name_fields_as_the_report_shows_them() {
        let node = |id: &str, kind: &str, name: &str, caption: &str, children: Value| {
            json!({"node_id": id, "kind": kind, "origin_kind": "tableau", "origin_tag": kind,
            "name": name, "attributes": {"caption": caption}, "raw_payload": null, "children": children})
        };
        let columns = json!([
            node("c", "calculation", "[Calculation_7]", "Margin", json!([])),
            node("d", "field", "[Region]", "", json!([])),
        ]);
        let source = node("s", "datasource", "federated.0ab", "Orders", columns);
        let root = node("r", "document", "book", "", json!([source]));
        let document = SourceAst::from_value(json!({"schema_version": "2.0.0",
            "origin_kind": "tableau", "root": root, "provenance": null, "metadata": {}}))
        .unwrap();
        let titles = FieldTitles::read(&document);
        for (reference, shown) in [
            ("[Calculation_7]", "Margin"),
            ("[federated.0ab].[usr:Calculation_7:nk:1]", "Margin"),
            ("[federated.0ab].[sum:Region:qk]", "Region"),
            ("[federated.0ab].[:Measure Names]", "Measure Names"),
            ("[federated.0ab].[Region]", "Region"),
            ("Calculation_7 by month", "Calculation_7 by month"),
        ] {
            assert_eq!(titles.reference(reference), shown, "{reference}");
        }
        for (name, shown) in [
            ("Calculation_7", "Margin"),
            ("federated.0ab.Calculation_7", "Margin"),
            ("federated.0ab.Region", "Region"),
            ("Action (Region)", "Action (Region)"),
        ] {
            assert_eq!(titles.field(name), shown, "{name}");
        }
    }
}
