use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use dataviz_pycompat::{casefold, is_printable, strip};
use dataviz_render_plan::{compile, custom_spec};
use dataviz_service_core::ServiceError;
use serde_json::{Map, Value, json};

use crate::errors::render_plan_worker_failed;
use crate::ir_compiler::{items, text};
use crate::pyjson::repr_character;

const PROTOCOL: &str = "dataviz.render_plan.v1";
const MAX_EXPRESSION_DEPTH: usize = 52;
const AGGREGATIONS: [&str; 7] = [
    "sum",
    "avg",
    "count",
    "count_distinct",
    "min",
    "max",
    "median",
];
const NATIVE_INTENTS: [&str; 44] = [
    "bar",
    "stacked_bar",
    "percent_stacked_bar",
    "column",
    "stacked_column",
    "percent_stacked_column",
    "line",
    "area",
    "stacked_area",
    "percent_stacked_area",
    "multi_row_card",
    "shape",
    "circle_view",
    "density",
    "radar",
    "sankey",
    "word_cloud",
    "sunburst",
    "polygon",
    "ribbon",
    "packed_bubbles",
    "gantt",
    "pie",
    "donut",
    "scatter",
    "treemap",
    "heatmap",
    "funnel",
    "histogram",
    "box_plot",
    "bullet",
    "pareto",
    "lollipop",
    "combo",
    "map",
    "kpi_card",
    "table",
    "pivot_matrix",
    "waterfall",
    "gauge",
    "slicer_filter",
    "text_box",
    "container",
    "image",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RenderPlanFailure {
    Worker,
    Invalid,
}

impl RenderPlanFailure {
    pub fn into_service_error(self) -> ServiceError {
        match self {
            Self::Worker => render_plan_worker_failed(),
            Self::Invalid => ServiceError::internal("the custom visual specification is invalid"),
        }
    }
}

pub fn derive_render_plan(
    model: &Value,
    presentation: &Value,
    interaction: &Value,
) -> Result<Value, RenderPlanFailure> {
    for visual in items(presentation, "pages")
        .iter()
        .flat_map(|page| items(page, "visuals"))
        .filter(|visual| {
            visual["is_visible"] == true || visual["properties"]["shown_by_action"] == true
        })
    {
        let intent = text(visual, "intent");
        let spec = &visual["properties"]["custom_visual_spec"];
        if !NATIVE_INTENTS.contains(&intent) && !spec.is_null() && custom_spec(spec).is_err() {
            return Err(RenderPlanFailure::Invalid);
        }
    }
    let request =
        render_plan_request(model, presentation, interaction).ok_or(RenderPlanFailure::Worker)?;
    let mut body = compile(&request).map_err(|reason| {
        tracing::error!(%reason, "render_plan_compilation_failed");
        RenderPlanFailure::Worker
    })?;
    let mut names = HashSet::new();
    if !items(&body, "visuals")
        .iter()
        .all(|visual| names.insert(text(visual, "name")))
    {
        return Err(RenderPlanFailure::Worker);
    }
    drop_unrelated_slicer_filters(&mut body, model, presentation);
    declare_slicer_selections(&mut body, interaction);
    dataviz_render_plan::add_role_aggregations(&mut body, model);
    Ok(body)
}

fn pick(source: &Value, keys: &[&str]) -> Value {
    keys.iter()
        .map(|key| {
            (
                (*key).to_owned(),
                source.get(*key).cloned().unwrap_or(Value::Null),
            )
        })
        .collect::<Map<_, _>>()
        .into()
}

fn projected(value: &Value, key: &str, keys: &[&str]) -> Vec<Value> {
    items(value, key)
        .iter()
        .map(|item| pick(item, keys))
        .collect()
}

fn expression(value: &Value, inline: bool, depth: usize) -> Option<Value> {
    if value.is_null() {
        return Some(Value::Null);
    }
    if depth > MAX_EXPRESSION_DEPTH {
        return None;
    }
    let children = items(value, "children")
        .iter()
        .map(|child| expression(child, inline, depth + 1))
        .collect::<Option<Vec<_>>>()?;
    let operand = if inline && text(value, "kind") != "opaque" {
        value["value"].clone()
    } else {
        Value::Null
    };
    Some(json!({
        "kind": value["kind"],
        "name": value["name"],
        "entity": value["entity"],
        "value": operand,
        "data_type": value["data_type"],
        "op": value["op"],
        "distinct": value["distinct"],
        "children": children,
    }))
}

fn active_relationships(model: &Value) -> impl Iterator<Item = &Value> {
    items(model, "relationships")
        .iter()
        .filter(|relationship| relationship["active"] == true)
}

pub fn direct_lookups(model: &Value) -> BTreeMap<&str, Vec<&str>> {
    let mut ambiguous = BTreeSet::new();
    let mut seen = BTreeSet::new();
    for relationship in active_relationships(model) {
        let pair = (
            text(relationship, "from_entity"),
            text(relationship, "to_entity"),
        );
        let direct = matches!(
            text(relationship, "cardinality"),
            "many_to_one" | "one_to_one"
        ) && text(relationship, "cross_filter") == "single";
        if !seen.insert(pair) || !direct {
            ambiguous.insert(pair);
        }
    }
    let mut lookups: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for &(fact, dimension) in seen.difference(&ambiguous) {
        lookups.entry(fact).or_default().push(dimension);
    }
    lookups
        .keys()
        .map(|fact| (*fact, reachable(fact, &lookups)))
        .collect()
}

fn reachable<'a>(fact: &'a str, lookups: &BTreeMap<&'a str, Vec<&'a str>>) -> Vec<&'a str> {
    let mut seen = BTreeSet::from([fact]);
    let mut frontier = BTreeSet::from([fact]);
    let mut duplicates = BTreeSet::new();
    for _ in 0..4 {
        let mut following = BTreeSet::new();
        for child in frontier
            .iter()
            .filter_map(|parent| lookups.get(parent))
            .flatten()
        {
            if seen.insert(*child) {
                following.insert(*child);
            } else {
                duplicates.insert(*child);
            }
        }
        frontier = following;
        if frontier.is_empty() {
            break;
        }
    }
    seen.into_iter()
        .filter(|name| *name != fact && !duplicates.contains(name))
        .collect()
}

fn links(model: &Value) -> impl Iterator<Item = [&str; 4]> {
    active_relationships(model).map(|relationship| {
        ["from_entity", "to_entity", "cardinality", "cross_filter"]
            .map(|key| text(relationship, key))
    })
}

pub fn related_lookups(model: &Value) -> Option<Value> {
    dataviz_render_plan::related_lookups(&json!(direct_lookups(model)), links(model))
}

pub fn spread_lookups(model: &Value) -> Option<Value> {
    dataviz_render_plan::spread_lookups(&json!(direct_lookups(model)), links(model))
}

pub fn bridged_lookups(model: &Value) -> Option<Value> {
    dataviz_render_plan::bridged_lookups(active_relationships(model))
}

pub fn unique_keys(model: &Value) -> BTreeMap<&str, BTreeSet<&str>> {
    let mut keys: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
    for relationship in active_relationships(model) {
        if text(relationship, "cardinality") == "many_to_one"
            && text(relationship, "join_key_mode") != "date_part"
            && let [Value::String(key)] = items(relationship, "to_fields")
        {
            keys.entry(text(relationship, "to_entity"))
                .or_default()
                .insert(key);
        }
    }
    keys
}

pub fn row_links(model: &Value) -> Vec<[&str; 4]> {
    let ends = |link: &'_ Value| {
        let mut pair = ["from_entity", "to_entity"].map(|key| text(link, key).to_owned());
        pair.sort();
        pair
    };
    let mut links: BTreeMap<[String; 2], usize> = BTreeMap::new();
    for link in active_relationships(model) {
        *links.entry(ends(link)).or_default() += 1;
    }
    active_relationships(model)
        .filter(|link| {
            matches!(text(link, "cardinality"), "many_to_one" | "one_to_one")
                && text(link, "join_key_mode") != "date_part"
                && links.get(&ends(link)) == Some(&1)
        })
        .filter_map(|link| {
            let (Some([from]), Some([to])) = (
                link["from_fields"].as_array().map(Vec::as_slice),
                link["to_fields"].as_array().map(Vec::as_slice),
            ) else {
                return None;
            };
            Some([
                text(link, "from_entity"),
                from.as_str()?,
                text(link, "to_entity"),
                to.as_str()?,
            ])
        })
        .collect()
}

pub fn filter_reach(model: &Value) -> BTreeMap<&str, BTreeSet<&str>> {
    dataviz_render_plan::filter_reach(
        items(model, "entities")
            .iter()
            .map(|entity| text(entity, "name")),
        active_relationships(model).map(|relationship| {
            ["from_entity", "to_entity", "cardinality", "cross_filter"]
                .map(|key| text(relationship, key))
        }),
    )
}

fn semantic_request(model: &Value, presentation: &Value) -> Option<Value> {
    let aggregated: HashSet<&str> = items(presentation, "pages")
        .iter()
        .flat_map(|page| items(page, "visuals"))
        .filter(|visual| {
            visual["is_visible"] == true || visual["properties"]["shown_by_action"] == true
        })
        .flat_map(|visual| items(visual, "bindings"))
        .filter(|binding| AGGREGATIONS.contains(&text(binding, "aggregation")))
        .map(|binding| text(binding, "field_name"))
        .collect();
    let mut entities = Vec::new();
    for entity in items(model, "entities") {
        let mut fields = Vec::new();
        for field in items(entity, "fields") {
            fields.push(json!({
                "name": field["name"],
                "hidden": field["hidden"],
                "expression": expression(&field["expression"], false, 0)?,
            }));
        }
        entities.push(json!({
            "name": entity["name"],
            "hidden": entity["hidden"],
            "fields": fields,
        }));
    }
    let mut metrics = Vec::new();
    for metric in items(model, "metrics") {
        let body = &metric["expression"];
        let inline =
            aggregated.contains(text(metric, "name")) && dataviz_render_plan::needs_operands(body);
        metrics.push(json!({
            "name": metric["name"],
            "entity": metric["entity"],
            "hidden": metric["hidden"],
            "format_string": metric["format_string"],
            "expression": expression(body, inline, 0)?,
        }));
    }
    let mut filters = Vec::new();
    for filter in items(model, "filters") {
        let mut request = json!({
            "name": filter["name"],
            "target": expression(&filter["target"], false, 0)?,
            "operator": filter["operator"],
            "values": filter["values"],
            "applies_to": filter["applies_to"],
        });
        if let Some(context) = filter.get("context") {
            request["context"] = context.clone();
        }
        filters.push(request);
    }
    let mut request = json!({
        "schema_version": model["schema_version"],
        "name": model["name"],
        "lookups": direct_lookups(model),
        "filter_reach": filter_reach(model),
        "entities": entities,
        "metrics": metrics,
        "parameters": projected(model, "parameters", &["name"]),
        "filters": filters,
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
    Some(request)
}

fn visual_request(visual: &Value) -> Value {
    let source = &visual["properties"];
    let mut properties = Map::new();
    for key in dataviz_render_plan::VISUAL_PROPERTIES {
        if let Some(value) = source.get(key) {
            properties.insert(key.into(), value.clone());
        }
    }
    if source.get("query_unavailable_reason").is_some() {
        properties.insert("query_unavailable_reason".into(), true.into());
    }
    let mut request = json!({
        "visual_id": visual["visual_id"],
        "intent": visual["intent"],
        "title": visual["title"],
        "is_visible": visual["is_visible"],
        "geometry": pick(
            &visual["geometry"],
            &["x", "y", "width", "height", "z_index", "layout_mode"],
        ),
        "properties": properties,
        "bindings": projected(
            visual,
            "bindings",
            &["binding_id", "field_name", "role", "aggregation", "sort_order", "format_string", "display_name"],
        ),
    });
    if let Some(order) = visual["accessibility"]["tab_index"]
        .as_i64()
        .filter(|n| *n != 0)
    {
        request["tab_order"] = order.into();
    }
    request
}

fn presentation_request(presentation: &Value) -> Value {
    let pages: Vec<_> = items(presentation, "pages")
        .iter()
        .map(|page| {
            let visuals: Vec<_> = items(page, "visuals").iter().map(visual_request).collect();
            json!({
                "page_id": page["page_id"],
                "name": page["name"],
                "display_name": page["display_name"],
                "visuals": visuals,
            })
        })
        .collect();
    json!({"pages": pages})
}

const CONDITION: [&str; 6] = [
    "filter_id",
    "scope",
    "target_visual_ids",
    "target_field",
    "operator",
    "values",
];

fn conditions(value: &Value, key: &str, presentation: &Value) -> Vec<Value> {
    items(value, key)
        .iter()
        .map(|item| {
            let mut request = pick(item, &CONDITION);
            if dataviz_render_plan::is_unreached_slicer(item, value, presentation)
                || dataviz_render_plan::is_unselected_slicer(item)
            {
                request["is_unselected"] = true.into();
            }
            request
        })
        .collect()
}

fn interaction_request(interaction: &Value, presentation: &Value) -> Value {
    let pages: Vec<_> = items(interaction, "pages")
        .iter()
        .map(|page| {
            json!({
                "page_id": page["page_id"],
                "filters": conditions(page, "filters", presentation),
                "cross_filters": projected(
                    page,
                    "cross_filters",
                    &["rule_id", "source_visual_id", "target_visual_ids", "behavior"],
                ),
                "drills": projected(page, "drills", &["drill_id", "target_visual_id"]),
                "navigations": projected(
                    page,
                    "navigations",
                    &["action_id", "trigger_source_id", "target_page_id", "kind"],
                ),
                "selections": projected(page, "selections", &["selection_id"]),
                "tooltips": projected(page, "tooltips", &["tooltip_id"]),
            })
        })
        .collect();
    json!({
        "global_filters": conditions(interaction, "global_filters", presentation),
        "pages": pages,
    })
}

fn casefolds(model: &Value, presentation: &Value) -> Map<String, Value> {
    let mut folds = Map::new();
    let mut fold = |alias: &str| {
        folds.insert(alias.to_owned(), casefold(alias).into());
    };
    for token in items(model, "filters")
        .iter()
        .flat_map(|filter| items(filter, "applies_to"))
        .filter_map(Value::as_str)
    {
        fold(strip(token));
    }
    for (index, page) in items(presentation, "pages").iter().enumerate() {
        for key in ["page_id", "name", "display_name"] {
            fold(text(page, key));
        }
        fold(&(index + 1).to_string());
        for visual in items(page, "visuals") {
            fold(text(visual, "visual_id"));
        }
    }
    folds
}

fn collect_escapes(value: &Value, escapes: &mut Map<String, Value>) {
    let mut scan = |source: &str| {
        for character in source.chars().filter(|character| !is_printable(*character)) {
            escapes.insert(character.to_string(), repr_character(character).into());
        }
    };
    match value {
        Value::String(source) => scan(source),
        Value::Array(entries) => {
            for entry in entries {
                collect_escapes(entry, escapes);
            }
        }
        Value::Object(entries) => {
            entries.keys().for_each(|key| scan(key));
            for entry in entries.values() {
                collect_escapes(entry, escapes);
            }
        }
        _ => {}
    }
}

fn render_plan_request(model: &Value, presentation: &Value, interaction: &Value) -> Option<Value> {
    let mut request = json!({
        "protocol": PROTOCOL,
        "model": semantic_request(model, presentation)?,
        "presentation": presentation_request(presentation),
        "interaction": interaction_request(interaction, presentation),
        "casefold": casefolds(model, presentation),
    });
    let mut escapes = Map::new();
    collect_escapes(&request, &mut escapes);
    request["repr_escapes"] = escapes.into();
    Some(request)
}

fn declare_slicer_selections(body: &mut Value, interaction: &Value) {
    let mut saved: HashMap<(&str, &str), Vec<Value>> = HashMap::new();
    for condition in items(interaction, "pages")
        .iter()
        .flat_map(|page| items(page, "filters"))
        .filter(|condition| condition["is_interactive_slicer"] == true)
    {
        for target in items(condition, "target_visual_ids")
            .iter()
            .filter_map(Value::as_str)
        {
            saved
                .entry((text(condition, "filter_id"), target))
                .or_default()
                .extend_from_slice(items(condition, "values"));
        }
    }
    for rule in body
        .get_mut("interactions")
        .and_then(Value::as_array_mut)
        .into_iter()
        .flatten()
    {
        if text(rule, "kind") == "filter"
            && let Some(values) = saved.get(&(text(rule, "source"), text(rule, "target")))
        {
            rule["values"] = values.clone().into();
        }
    }
}

fn drop_unrelated_slicer_filters(body: &mut Value, model: &Value, presentation: &Value) {
    let slicers: HashSet<&str> = items(presentation, "pages")
        .iter()
        .flat_map(|page| items(page, "visuals"))
        .filter(|visual| {
            text(visual, "intent") == "slicer_filter"
                && matches!(
                    text(&visual["properties"], "pbir_visual_type"),
                    "slicer" | "advancedSlicerVisual"
                )
        })
        .map(|visual| text(visual, "visual_id"))
        .collect();
    if slicers.is_empty() {
        return;
    }
    let sources: HashMap<String, Vec<String>> = items(body, "visuals")
        .iter()
        .filter(|visual| visual["query"].is_object())
        .map(|visual| {
            (
                text(visual, "name").to_owned(),
                dataviz_render_plan::query_sources(&visual["query"]),
            )
        })
        .collect();
    let reach = filter_reach(model);
    if let Some(rules) = body.get_mut("interactions").and_then(Value::as_array_mut) {
        rules.retain(|rule| {
            let source = text(rule, "source");
            let (Some(from), Some(to)) = (sources.get(source), sources.get(text(rule, "target")))
            else {
                return true;
            };
            text(rule, "kind") != "filter"
                || !slicers.contains(source)
                || dataviz_render_plan::filters_sources(&reach, from, to)
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn relationship(from: &str, to: &str, cardinality: &str, cross_filter: &str) -> Value {
        json!({
            "from_entity": from, "to_entity": to, "cardinality": cardinality,
            "cross_filter": cross_filter, "active": true
        })
    }

    #[test]
    fn row_links_name_the_only_single_column_join_between_two_tables() {
        let link = |from: &str, to: &str, change: Value| {
            let mut link = relationship(from, to, "many_to_one", "single");
            link["from_fields"] = json!(["Key"]);
            link["to_fields"] = json!(["Id"]);
            for (key, value) in change.as_object().unwrap() {
                link[key] = value.clone();
            }
            link
        };
        let model = json!({"relationships": [
            link("Sales", "Region", json!({})),
            link("Sales", "Date", json!({})),
            link("Date", "Sales", json!({"from_fields": ["Other"]})),
            link("Sales", "Day", json!({"join_key_mode": "date_part"})),
            link("Sales", "Pair", json!({"to_fields": ["Id", "Code"]})),
            link("Sales", "Many", json!({"cardinality": "many_to_many"})),
            link("Sales", "Off", json!({"active": false})),
        ]});
        assert_eq!(row_links(&model), [["Sales", "Key", "Region", "Id"]]);
    }

    #[test]
    fn only_the_target_of_an_active_many_to_one_relationship_is_unique() {
        let link = |cardinality: &str, fields: Value| {
            let mut link = relationship("Sales", "People", cardinality, "single");
            link["to_fields"] = fields;
            link
        };
        let mut inactive = link("many_to_one", json!(["Email"]));
        inactive["active"] = json!(false);
        let mut truncated = link("many_to_one", json!(["Hired"]));
        truncated["join_key_mode"] = json!("date_part");
        let model = json!({"relationships": [
            link("many_to_one", json!(["Id"])),
            link("many_to_many", json!(["Team"])),
            link("many_to_one", json!(["Region", "Number"])),
            inactive,
            truncated,
        ]});
        assert_eq!(json!(unique_keys(&model)), json!({"People": ["Id"]}));
    }

    #[test]
    fn tab_order_is_projected_only_for_ranked_or_excluded_visuals() {
        for order in [1, -1, 0] {
            let request = visual_request(&json!({"accessibility":{"tab_index":order}}));
            assert_eq!(
                request.get("tab_order"),
                (order != 0).then(|| json!(order)).as_ref()
            );
        }
    }

    #[test]
    fn saved_slicer_selections_are_declared_in_their_rules() {
        let mut body = json!({"interactions": [
            {"source": "s", "target": "a", "kind": "filter", "values": []},
            {"source": "s", "target": "b", "kind": "highlight", "values": []},
        ]});
        let bound = |operator: &str, value: i64| {
            json!({"filter_id": "s", "is_interactive_slicer": true, "operator": operator,
                "values": [value], "target_visual_ids": ["a", "b"]})
        };
        let interaction = json!({"pages": [{"filters": [
            bound("greater_than_or_equals", 1), bound("less_than_or_equals", 9)]}]});
        declare_slicer_selections(&mut body, &interaction);
        assert_eq!(body["interactions"][0]["values"], json!([1, 9]));
        assert_eq!(body["interactions"][1]["values"], json!([]));
    }

    #[test]
    fn a_slicer_with_every_interaction_off_is_skipped() {
        let presentation = json!({"pages": [
            {"page_id": "p", "visuals": [{"visual_id": "s"}, {"visual_id": "a"}]}]});
        let skipped = |behavior: &str| {
            let interaction = json!({"pages": [{
                "page_id": "p",
                "filters": [{"filter_id": "s", "is_interactive_slicer": true,
                    "operator": "equals", "values": ["West"], "target_visual_ids": []}],
                "cross_filters": [{"rule_id": "r", "source_visual_id": "s",
                    "target_visual_ids": ["a"], "behavior": behavior}],
            }]});
            interaction_request(&interaction, &presentation)["pages"][0]["filters"][0]["is_unselected"]
                == true
        };
        assert!(skipped("none"));
        assert!(!skipped("filter"));
    }

    #[test]
    fn lookups_follow_single_direction_chains_and_drop_ambiguous_paths() {
        let model = json!({
            "entities": [{"name": "F"}, {"name": "D"}, {"name": "S"}, {"name": "X"}],
            "relationships": [
                relationship("F", "D", "many_to_one", "single"),
                relationship("D", "S", "many_to_one", "single"),
                relationship("F", "X", "many_to_one", "both")
            ]
        });
        assert_eq!(
            direct_lookups(&model),
            BTreeMap::from([("D", vec!["S"]), ("F", vec!["D", "S"])])
        );
        assert_eq!(
            filter_reach(&model),
            BTreeMap::from([
                ("D", BTreeSet::from(["S"])),
                ("F", BTreeSet::from(["D", "S", "X"])),
                ("S", BTreeSet::new()),
                ("X", BTreeSet::from(["D", "F", "S"])),
            ])
        );

        let diamond = json!({"relationships": [
            relationship("F", "A", "many_to_one", "single"),
            relationship("F", "B", "many_to_one", "single"),
            relationship("A", "C", "many_to_one", "single"),
            relationship("B", "C", "many_to_one", "single")
        ]});
        assert_eq!(direct_lookups(&diamond)["F"], ["A", "B"]);
        assert_eq!(related_lookups(&model), Some(json!({"F": ["X"]})));
        assert_eq!(related_lookups(&diamond), None);
        let request = |model: &Value| semantic_request(model, &json!({})).unwrap();
        assert_eq!(request(&model)["related_lookups"], json!({"F": ["X"]}));
        assert!(request(&diamond).get("related_lookups").is_none());
        assert!(request(&model).get("bridged_lookups").is_none());
        let link = |from: &str, cross_filter: &str| {
            let mut link = relationship(from, "B", "many_to_one", cross_filter);
            link["from_fields"] = json!(["k"]);
            link["to_fields"] = json!(["k"]);
            link
        };
        let shared = json!({"relationships": [link("F", "single"), link("E", "both")]});
        assert_eq!(request(&shared)["bridged_lookups"], json!({"F": ["E"]}));
    }

    #[test]
    fn invalid_custom_specifications_are_not_worker_failures() {
        let presentation = json!({"pages": [{"visuals": [{
            "is_visible": true,
            "intent": "custom_visual",
            "properties": {"custom_visual_spec": "broken"}
        }]}]});
        assert_eq!(
            derive_render_plan(&json!({}), &presentation, &json!({})),
            Err(RenderPlanFailure::Invalid)
        );
    }
}
