use crate::adapter::{measure_home, metric_home};
use crate::conversions::power_bi_format;
use crate::model::{PresentationIR, SemanticModel, VisualPresentation};
use crate::pbir::ResolvedBinding;
use dataviz_powerbi_compiler::pbir_format;
use dataviz_render_plan::{
    MAX_INLINE_VALUES, RankedValue, inline_reference, inline_roles, ranked_values,
};
use serde_json::{Map, Value, json};
use std::collections::{BTreeSet, HashMap};

const RANKED_TABLES: &str = "ranked_tables";
const VALUE: &str = "…";
pub(crate) const LOST_TEXT: &str =
    "a calculated value of this text could not be written as a Power BI query; exported as “…”";

pub(crate) fn has_ranked_text(view: &PresentationIR) -> bool {
    view.pages
        .iter()
        .flat_map(|page| &page.visuals)
        .any(|visual| visual.properties.get("inline_values").is_some())
}

pub(crate) fn loses_ranked_text(visual: &VisualPresentation, bindings: &[ResolvedBinding]) -> bool {
    visual.properties.get("inline_values").is_some() && InlineText::read(visual, bindings).is_none()
}

pub(crate) fn place_ranked_text(
    model: &SemanticModel,
    view: &mut PresentationIR,
    surrogates: &HashMap<(String, String), String>,
) {
    let (home, _) = measure_home(model);
    let is_field = |entity: &str, name: &str| {
        model
            .entities
            .iter()
            .find(|known| known.name == entity)
            .is_some_and(|known| known.fields.iter().any(|field| field.name == name))
            && !surrogates.contains_key(&(entity.to_owned(), name.to_owned()))
    };
    for visual in view.pages.iter_mut().flat_map(|page| &mut page.visuals) {
        let Ok(ranked) = ranked_values(&visual.properties) else {
            continue;
        };
        let tables: Map<String, Value> = ranked
            .iter()
            .filter(|value| {
                is_field(value.entity, value.key)
                    && value
                        .column
                        .is_none_or(|column| is_field(value.entity, column))
            })
            .filter_map(|value| {
                let metric = model
                    .metrics
                    .iter()
                    .find(|metric| metric.name == value.measure)?;
                let table = metric_home(metric, model, &home);
                Some((inline_reference(value.position), json!(table)))
            })
            .collect();
        if !tables.is_empty() {
            visual.properties[RANKED_TABLES] = Value::Object(tables);
        }
    }
}

pub(crate) struct InlineText<'a> {
    visual: &'a VisualPresentation,
    bindings: &'a [ResolvedBinding],
    ranked: Vec<RankedValue<'a>>,
}

impl<'a> InlineText<'a> {
    pub(crate) fn read(
        visual: &'a VisualPresentation,
        bindings: &'a [ResolvedBinding],
    ) -> Option<Self> {
        let ranked = ranked_values(&visual.properties).ok()?;
        let text = Self {
            visual,
            bindings,
            ranked,
        };
        (text.has_known_values() && text.shows_every_value()).then_some(text)
    }

    fn count(&self) -> usize {
        self.bindings.len() + self.ranked.len()
    }

    fn has_known_values(&self) -> bool {
        let declared = self.visual.bindings.len();
        (1..=MAX_INLINE_VALUES).contains(&self.count())
            && (declared == 0 || declared == self.bindings.len())
            && self.has_value_roles()
            && self.bindings.iter().all(|binding| {
                let aggregation = binding.aggregation.as_deref().unwrap_or_default();
                !binding.name.is_empty()
                    && !binding.table.is_empty()
                    && (self.count() == 1 || aggregation.is_empty())
            })
            && self.ranked.iter().all(|value| self.table(value).is_some())
    }

    fn has_value_roles(&self) -> bool {
        if self.bindings.iter().all(|binding| binding.role == "value") {
            return true;
        }
        let names: Vec<String> = (0..self.bindings.len()).map(|at| at.to_string()).collect();
        inline_roles(&names, &self.ranked)
            .iter()
            .filter(|(_, reference)| names.contains(reference))
            .all(|(role, _)| self.bindings.iter().any(|binding| binding.role == *role))
    }

    fn shows_every_value(&self) -> bool {
        let mut shown = BTreeSet::new();
        let mut position = 0;
        let paragraphs = self.visual.properties["paragraphs"].as_array();
        for paragraph in paragraphs.into_iter().flatten() {
            if paragraph.get("textRuns").is_some() {
                return false;
            }
            for run in paragraph["runs"].as_array().into_iter().flatten() {
                let has_value = run.get("value").is_some();
                if self.count() > 1
                    && (run.get("cases").is_some() || (has_value && !run["value"].is_string()))
                {
                    return false;
                }
                let is_plain = run.get("measure_ref").is_some();
                if !is_plain && run.get("value_ref").is_none() {
                    continue;
                }
                position += 1;
                let is_known = if is_plain {
                    run.get("value_ref").is_none()
                        && self
                            .binding(run)
                            .is_some_and(|binding| shown.insert(&binding.name))
                } else {
                    self.ranked(run)
                        .is_some_and(|value| value.position == position)
                };
                if !is_known || run["text"] != VALUE || has_value {
                    return false;
                }
            }
        }
        shown.len() == self.bindings.len() && position == self.count()
    }

    fn binding(&self, run: &Value) -> Option<&'a ResolvedBinding> {
        let name = run["measure_ref"].as_str()?.strip_prefix("measure:")?;
        self.bindings
            .iter()
            .find(|binding| binding.kind == "measure" && binding.name == name)
    }

    fn ranked(&self, run: &Value) -> Option<&RankedValue<'a>> {
        let reference = run["value_ref"].as_str()?;
        self.ranked
            .iter()
            .find(|value| inline_reference(value.position) == reference)
    }

    fn table(&self, value: &RankedValue<'_>) -> Option<&'a str> {
        self.visual.properties[RANKED_TABLES][inline_reference(value.position)].as_str()
    }

    pub(crate) fn value(&self, run: &Value, id: &str) -> Option<Value> {
        if let Some(binding) = self.binding(run) {
            return Some(measure_value(binding, id));
        }
        let value = self.ranked(run)?;
        Some(ranked_value(value, self.table(value)?, id))
    }
}

fn entry(id: &str, query: Value, shown: &str, utterance: &str, format: Option<&str>) -> Value {
    let mut properties = json!({"expr": {"expr": {
        "Aggregation": {"Expression": {"Column": {"Expression": {"Subquery": {"Query": query}},
            "Property": shown}}, "Function": 3},
        "Annotations": {"NaturalLanguage": {"version": 1, "kind": "NaturalLanguage",
            "annotation": {"name": id, "utterance": utterance}}}
    }}});
    if let Some(format) = format.filter(|format| !format.is_empty()) {
        properties["formatString"] = pbir_format::text_literal(&power_bi_format(format));
    }
    json!({"properties": properties, "selector": {"id": id}})
}

fn measure_value(binding: &ResolvedBinding, id: &str) -> Value {
    let name = format!("{}.{}", binding.table, binding.name);
    let query = json!({
        "Version": 2, "From": [{"Name": "o", "Entity": binding.table, "Type": 0}],
        "Select": [{"Measure": {"Expression": {"SourceRef": {"Source": "o"}},
            "Property": binding.name}, "Name": name}]
    });
    let format = binding.format_string.as_deref();
    entry(id, query, &name, &binding.name, format)
}

fn ranked_value(value: &RankedValue<'_>, table: &str, id: &str) -> Value {
    let owner = if table == value.entity { "k" } else { "m" };
    let property = |kind: &str, source: &str, name: &str| json!({kind: {"Expression": {"SourceRef": {"Source": source}}, "Property": name}});
    let mut from = vec![json!({"Name": "k", "Entity": value.entity, "Type": 0})];
    if owner == "m" {
        from.push(json!({"Name": "m", "Entity": table, "Type": 0}));
    }
    let (direction, end) = if value.is_descending {
        (2, "highest")
    } else {
        (1, "lowest")
    };
    let order = json!([{"Direction": direction,
        "Expression": property("Measure", owner, value.measure)}]);
    let mut key = property("Column", "k", value.key);
    let filter = json!([{"Condition": {"In": {"Expressions": [key],
        "Table": {"SourceRef": {"Source": "subquery"}}}}}]);
    key["Name"] = json!(format!("{}.{}", value.entity, value.key));
    let inner = json!({"Version": 2, "From": from, "Select": [key], "OrderBy": order, "Top": 1});
    from.push(json!({"Name": "subquery", "Expression": {"Subquery": {"Query": inner}}, "Type": 2}));
    let (mut selected, name) = match value.column {
        Some(column) => (
            property("Column", "k", column),
            format!("{}.{column}", value.entity),
        ),
        None => (
            property("Measure", owner, value.measure),
            format!("{table}.{}", value.measure),
        ),
    };
    selected["Name"] = json!(name);
    let mut query = json!({"Version": 2, "From": from, "Select": [selected], "Where": filter});
    if value.column.is_some() {
        query["OrderBy"] = order;
    }
    let shown = value.column.unwrap_or(value.measure);
    let utterance = format!(
        "{shown} of the {} with the {end} {}",
        value.key, value.measure
    );
    entry(id, query, &name, &utterance, value.format)
}
