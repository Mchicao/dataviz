use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use dataviz_pycompat::{casefold, is_printable, strip};
use dataviz_semantic_authoring::value::{py_str, text};
use dataviz_semantic_authoring::{SemanticModel, Target, readable_label};
use dataviz_service_core::{ServiceError, ServiceResult};
use serde_json::{Map, Value, json};

use crate::ir::{CanonicalIr, items};

const PROTOCOL: &str = "dataviz.render_plan.v1";
const AGGREGATIONS: [&str; 7] = [
    "sum",
    "avg",
    "count",
    "count_distinct",
    "min",
    "max",
    "median",
];

fn pick(source: &Value, keys: &[&str]) -> Value {
    Value::Object(
        keys.iter()
            .map(|key| {
                (
                    (*key).to_owned(),
                    source.get(*key).cloned().unwrap_or(Value::Null),
                )
            })
            .collect(),
    )
}

fn expression(value: &Value, inline: bool) -> Value {
    if value.is_null() {
        return Value::Null;
    }
    let operand = if inline && text(value, "kind") != "opaque" {
        value["value"].clone()
    } else {
        Value::Null
    };
    json!({
        "kind": value["kind"],
        "name": value["name"],
        "entity": value["entity"],
        "value": operand,
        "data_type": value["data_type"],
        "op": value["op"],
        "distinct": value["distinct"],
        "children": items(value, "children")
            .iter()
            .map(|child| expression(child, inline))
            .collect::<Vec<_>>(),
    })
}

fn active(relationship: &&Value) -> bool {
    relationship["active"] == Value::Bool(true)
}

fn direct_lookups(model: &SemanticModel) -> BTreeMap<String, Vec<String>> {
    let mut ambiguous = BTreeSet::new();
    let mut seen = BTreeSet::new();
    for relationship in model.section(Target::Relationship).iter().filter(active) {
        let pair = (
            text(relationship, "from_entity"),
            text(relationship, "to_entity"),
        );
        if seen.contains(&pair)
            || !matches!(
                text(relationship, "cardinality"),
                "many_to_one" | "one_to_one"
            )
            || text(relationship, "cross_filter") != "single"
        {
            ambiguous.insert(pair);
        }
        seen.insert(pair);
    }
    let mut lookups: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for &(fact, dimension) in seen.difference(&ambiguous) {
        lookups.entry(fact).or_default().push(dimension);
    }
    lookups
        .keys()
        .map(|fact| ((*fact).to_owned(), reachable(fact, &lookups)))
        .collect()
}

fn reachable(fact: &str, lookups: &BTreeMap<&str, Vec<&str>>) -> Vec<String> {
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
        .map(str::to_owned)
        .collect()
}

fn links(model: &SemanticModel) -> impl Iterator<Item = [&str; 4]> {
    model
        .section(Target::Relationship)
        .iter()
        .filter(active)
        .map(|relationship| {
            ["from_entity", "to_entity", "cardinality", "cross_filter"]
                .map(|key| text(relationship, key))
        })
}

fn related_lookups(model: &SemanticModel) -> Option<Value> {
    dataviz_render_plan::related_lookups(&json!(direct_lookups(model)), links(model))
}

fn spread_lookups(model: &SemanticModel) -> Option<Value> {
    dataviz_render_plan::spread_lookups(&json!(direct_lookups(model)), links(model))
}

fn filter_reach(model: &SemanticModel) -> BTreeMap<&str, BTreeSet<&str>> {
    dataviz_render_plan::filter_reach(
        model
            .section(Target::Entity)
            .iter()
            .map(|entity| text(entity, "name")),
        model
            .section(Target::Relationship)
            .iter()
            .filter(active)
            .map(|relationship| {
                ["from_entity", "to_entity", "cardinality", "cross_filter"]
                    .map(|key| text(relationship, key))
            }),
    )
}

fn condition(value: &Value, unreached: bool) -> Value {
    let mut request = pick(
        value,
        &[
            "filter_id",
            "scope",
            "target_visual_ids",
            "target_field",
            "operator",
            "values",
        ],
    );
    if unreached || dataviz_render_plan::is_unselected_slicer(value) {
        request["is_unselected"] = Value::Bool(true);
    }
    request
}

fn projected(value: &Value, key: &str, keys: &[&str]) -> Vec<Value> {
    items(value, key)
        .iter()
        .map(|item| pick(item, keys))
        .collect()
}

fn semantic_request(ir: &CanonicalIr) -> Value {
    let model = &ir.semantic;
    let aggregated: HashSet<&str> = items(&ir.presentation, "pages")
        .iter()
        .flat_map(|page| items(page, "visuals"))
        .filter(|visual| {
            visual["is_visible"] == true || visual["properties"]["shown_by_action"] == true
        })
        .flat_map(|visual| items(visual, "bindings"))
        .filter(|binding| AGGREGATIONS.contains(&text(binding, "aggregation")))
        .map(|binding| text(binding, "field_name"))
        .collect();
    let entities: Vec<Value> = model
        .section(Target::Entity)
        .iter()
        .map(|entity| {
            json!({
                "name": entity["name"],
                "hidden": entity["hidden"],
                "fields": items(entity, "fields")
                    .iter()
                    .map(|field| json!({
                        "name": field["name"],
                        "hidden": field["hidden"],
                        "expression": expression(&field["expression"], false),
                    }))
                    .collect::<Vec<_>>(),
            })
        })
        .collect();
    let metrics: Vec<Value> = model
        .section(Target::Metric)
        .iter()
        .map(|metric| {
            let body = &metric["expression"];
            let inline = aggregated.contains(text(metric, "name"))
                && dataviz_render_plan::needs_operands(body);
            json!({
                "name": metric["name"],
                "entity": metric["entity"],
                "hidden": metric["hidden"],
                "format_string": metric["format_string"],
                "expression": expression(body, inline),
            })
        })
        .collect();
    let filters: Vec<Value> = model
        .section(Target::Filter)
        .iter()
        .map(|filter| {
            let mut request = json!({
                "name": filter["name"],
                "target": expression(&filter["target"], false),
                "operator": filter["operator"],
                "values": filter["values"],
                "applies_to": filter["applies_to"],
            });
            if let Some(context) = filter.get("context") {
                request["context"] = context.clone();
            }
            request
        })
        .collect();
    let parameters: Vec<Value> = model
        .section(Target::Parameter)
        .iter()
        .map(|parameter| pick(parameter, &["name"]))
        .collect();
    let mut request = json!({
        "schema_version": dataviz_semantic_authoring::MODEL_SCHEMA_VERSION,
        "name": model.name,
        "lookups": direct_lookups(model),
        "filter_reach": filter_reach(model),
        "entities": entities,
        "metrics": metrics,
        "parameters": parameters,
        "filters": filters,
    });
    if let Some(related) = related_lookups(model) {
        request["related_lookups"] = related;
    }
    if let Some(spread) = spread_lookups(model) {
        request["spread_lookups"] = spread;
    }
    if let Some(bridged) = dataviz_render_plan::bridged_lookups(
        model.section(Target::Relationship).iter().filter(active),
    ) {
        request["bridged_lookups"] = bridged;
    }
    request
}

fn visual_request(visual: &Value) -> Value {
    let source = &visual["properties"];
    let mut properties = Map::new();
    for key in dataviz_render_plan::VISUAL_PROPERTIES {
        if let Some(value) = source.get(key) {
            properties.insert(key.to_owned(), value.clone());
        }
    }
    if source.get("query_unavailable_reason").is_some() {
        properties.insert("query_unavailable_reason".to_owned(), Value::Bool(true));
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
    let pages: Vec<Value> = items(presentation, "pages")
        .iter()
        .map(|page| {
            json!({
                "page_id": page["page_id"],
                "name": page["name"],
                "display_name": page["display_name"],
                "visuals": items(page, "visuals").iter().map(visual_request).collect::<Vec<_>>(),
            })
        })
        .collect();
    json!({"pages": pages})
}

fn interaction_request(interaction: &Value, presentation: &Value) -> Value {
    let pages: Vec<Value> = items(interaction, "pages")
        .iter()
        .map(|page| {
            json!({
                "page_id": page["page_id"],
                "filters": items(page, "filters")
                    .iter()
                    .map(|item| condition(
                        item,
                        dataviz_render_plan::is_unreached_slicer(item, page, presentation),
                    ))
                    .collect::<Vec<_>>(),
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
        "global_filters": items(interaction, "global_filters")
            .iter()
            .map(|item| condition(item, false))
            .collect::<Vec<_>>(),
        "pages": pages,
    })
}

fn casefolds(ir: &CanonicalIr) -> Map<String, Value> {
    let mut folds = Map::new();
    let mut fold = |alias: &str| {
        folds.insert(alias.to_owned(), Value::String(casefold(alias)));
    };
    for filter in ir.semantic.section(Target::Filter) {
        for token in items(filter, "applies_to").iter().filter_map(Value::as_str) {
            fold(strip(token));
        }
    }
    for (index, page) in items(&ir.presentation, "pages").iter().enumerate() {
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
            let key = character.to_string();
            let rendered = py_str(&key);
            escapes.insert(
                key,
                Value::String(rendered[1..rendered.len() - 1].to_owned()),
            );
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

fn render_plan_request(ir: &CanonicalIr) -> Value {
    let mut request = json!({
        "protocol": PROTOCOL,
        "model": semantic_request(ir),
        "presentation": presentation_request(&ir.presentation),
        "interaction": interaction_request(&ir.interaction, &ir.presentation),
        "casefold": casefolds(ir),
    });
    let mut escapes = Map::new();
    collect_escapes(&request, &mut escapes);
    request["repr_escapes"] = Value::Object(escapes);
    request
}

fn drop_unrelated_slicer_filters(body: &mut Value, ir: &CanonicalIr) {
    let slicers: HashSet<&str> = items(&ir.presentation, "pages")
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
    let reach = filter_reach(&ir.semantic);
    if let Some(rules) = body["interactions"].as_array_mut() {
        rules.retain(|rule| {
            let source = text(rule, "source");
            let (Some(from), Some(to)) = (sources.get(source), sources.get(text(rule, "target")))
            else {
                return true;
            };
            !(text(rule, "kind") == "filter"
                && slicers.contains(source)
                && !dataviz_render_plan::filters_sources(&reach, from, to))
        });
    }
}

fn captions(ir: &CanonicalIr) -> HashMap<String, String> {
    let fields = ir
        .semantic
        .section(Target::Entity)
        .iter()
        .flat_map(|entity| {
            items(entity, "fields").iter().flat_map(move |field| {
                let name = text(field, "name");
                [
                    (format!("{}.{name}", text(entity, "name")), field),
                    (name.to_owned(), field),
                ]
            })
        });
    let metrics = ir.semantic.section(Target::Metric).iter();
    fields
        .chain(metrics.map(|metric| (text(metric, "name").to_owned(), metric)))
        .filter(|(_, item)| readable_label(item) != text(item, "name"))
        .map(|(name, item)| (name, readable_label(item).to_owned()))
        .collect()
}

fn caption<'a>(captions: &'a HashMap<String, String>, reference: &str) -> Option<&'a str> {
    let (_, name) = reference.split_once(':')?;
    captions
        .get(name)
        .or_else(|| captions.get(name.rsplit_once("__")?.0))
        .map(String::as_str)
}

pub(crate) fn label_roles(plan: &mut Value, ir: &CanonicalIr, base: Option<&CanonicalIr>) {
    let shown = captions(ir);
    let before = base.map(captions).unwrap_or_default();
    for visual in plan["visuals"].as_array_mut().into_iter().flatten() {
        let mut labels = visual["role_labels"]
            .as_object()
            .cloned()
            .unwrap_or_default();
        let roles = visual["data_roles"].as_object().into_iter();
        for reference in roles.flat_map(Map::values).filter_map(Value::as_str) {
            if let Some(label) = caption(&shown, reference)
                && labels
                    .get(reference)
                    .is_none_or(|saved| saved.as_str() == caption(&before, reference))
            {
                labels.insert(reference.to_owned(), json!(label));
            }
        }
        if !labels.is_empty() {
            visual["role_labels"] = labels.into();
        }
    }
}

pub fn compile_render_plan(ir: &CanonicalIr) -> ServiceResult<Value> {
    let mut plan = compile_unlabelled(ir)?;
    label_roles(&mut plan, ir, None);
    Ok(plan)
}

pub(crate) fn compile_unlabelled(ir: &CanonicalIr) -> ServiceResult<Value> {
    let mut body = dataviz_render_plan::compile(&render_plan_request(ir))
        .map_err(|error| ServiceError::bad_request(error.to_string()))?;
    drop_unrelated_slicer_filters(&mut body, ir);
    dataviz_render_plan::add_role_aggregations(
        &mut body,
        &json!({"metrics": ir.semantic.section(Target::Metric)}),
    );
    Ok(body)
}

pub fn broken_visuals(base: &CanonicalIr, candidate: &CanonicalIr) -> ServiceResult<Vec<String>> {
    let failures = |ir| -> ServiceResult<Vec<(String, String)>> {
        let plan = compile_render_plan(ir)?;
        let bound: HashSet<&str> = items(&plan, "visuals")
            .iter()
            .filter(|visual| {
                visual["data_roles"]
                    .as_object()
                    .is_some_and(|roles| !roles.is_empty())
            })
            .map(|visual| text(visual, "name"))
            .collect();
        Ok(items(&plan["metadata"], "diagnostics")
            .iter()
            .filter(|item| text(item, "kind") == "query" && bound.contains(text(item, "name")))
            .map(|item| (text(item, "name").into(), text(item, "reason").into()))
            .collect())
    };
    let known: HashSet<String> = failures(base)?.into_iter().map(|(name, _)| name).collect();
    Ok(failures(candidate)?
        .into_iter()
        .filter(|(name, _)| !known.contains(name))
        .map(|(name, reason)| format!("visual {name}: {reason}"))
        .collect())
}

#[cfg(test)]
mod tests {
    use dataviz_semantic_authoring::value::{Equality, values_equal};

    use super::*;

    fn fixture() -> (Value, CanonicalIr) {
        let document: Value =
            serde_json::from_str(include_str!("../tests/fixtures/three_ir.json")).unwrap();
        let ir = CanonicalIr::parse(
            &document["semantic"],
            &document["presentation"],
            &document["interaction"],
        )
        .unwrap();
        (document, ir)
    }

    #[test]
    fn a_stored_model_offers_related_tables_only_through_two_way_relationships() {
        let (mut document, ir) = fixture();
        assert!(semantic_request(&ir).get("related_lookups").is_none());
        let link = &mut document["semantic"]["relationships"][1];
        link["cardinality"] = json!("one_to_one");
        link["cross_filter"] = json!("both");
        let ir = CanonicalIr::parse(
            &document["semantic"],
            &document["presentation"],
            &document["interaction"],
        )
        .unwrap();
        let request = semantic_request(&ir);
        assert_eq!(request["lookups"], json!({"Sales": ["Stores"]}));
        assert_eq!(
            request["related_lookups"],
            json!({"Countries": ["Stores"], "Sales": ["Countries"], "Stores": ["Countries"]})
        );
    }

    #[test]
    fn canonical_image_recompiles_without_a_query() {
        let (_, mut ir) = fixture();
        let visual = &mut ir.presentation["pages"][0]["visuals"][0];
        let reference = json!({
            "sha256": "a".repeat(64), "content_type": "image/png", "alt": "Logo", "fit": "contain"
        });
        visual["intent"] = json!("image");
        visual["bindings"] = json!([]);
        visual["properties"] = json!({"image":reference});
        visual["is_visible"] = json!(true);
        let plan = compile_render_plan(&ir).unwrap();
        let image = &plan["visuals"][0];
        assert_eq!(image["kind"], "image");
        assert_eq!(image["image"], reference);
        assert_eq!(image["liveness_policy"], "decorative");
        assert!(image["query"].is_null());
        ir.presentation["pages"][0]["visuals"][0]["properties"]["image"]["data"] = json!("inline");
        assert!(compile_render_plan(&ir).is_err());
    }

    #[test]
    fn canonical_shape_keeps_its_form_when_recompiled() {
        let (_, mut ir) = fixture();
        let visual = &mut ir.presentation["pages"][0]["visuals"][0];
        let shape = json!({"form": "ellipse", "fill": "#336699"});
        visual["intent"] = json!("shape");
        visual["bindings"] = json!([]);
        visual["properties"] = json!({"shape": shape});
        visual["is_visible"] = json!(true);
        let plan = compile_render_plan(&ir).unwrap();
        assert_eq!(plan["visuals"][0]["kind"], "shape");
        assert_eq!(plan["visuals"][0]["shape"], shape);
    }

    #[test]
    fn only_newly_broken_visuals_are_reported() {
        let (_, base) = fixture();
        let mut candidate = base.clone();
        let visual = candidate.presentation["pages"]
            .as_array_mut()
            .unwrap()
            .iter_mut()
            .flat_map(|page| page["visuals"].as_array_mut().unwrap())
            .find(|visual| !items(visual, "bindings").is_empty())
            .unwrap();
        visual["properties"]["sort_by_columns"] = json!([{"field_name":"Sales"}]);
        let name = text(visual, "visual_id").to_owned();
        assert_eq!(
            broken_visuals(&base, &candidate).unwrap(),
            [format!(
                "visual {name}: Executable query unavailable: sort_by_columns must map binding ids to field names"
            )]
        );
        assert!(broken_visuals(&candidate, &candidate).unwrap().is_empty());
    }

    #[test]
    fn render_plan_request_matches_the_python_bridge() {
        let (document, ir) = fixture();
        let request = render_plan_request(&ir);
        for section in [
            "protocol",
            "model",
            "presentation",
            "interaction",
            "casefold",
            "repr_escapes",
        ] {
            assert!(
                values_equal(
                    &request[section],
                    &document["request"][section],
                    Equality::Strict
                ),
                "{section}: {}",
                request[section]
            );
        }
    }

    #[test]
    fn render_plan_matches_the_python_compiler() {
        let (document, ir) = fixture();
        let plan = compile_render_plan(&ir).unwrap();
        assert!(
            values_equal(&plan, &document["plan"], Equality::Python),
            "{plan}"
        );
    }

    #[test]
    fn unselected_slicers_keep_visual_queries_executable() {
        let (document, ir) = fixture();
        let query = |plan: &Value| {
            items(plan, "visuals")
                .iter()
                .find(|visual| text(visual, "name") == "bar")
                .unwrap()["query"]
                .clone()
        };
        let compile = |interactive: bool| {
            let mut interaction = document["interaction"].clone();
            interaction["pages"][0]["filters"] = json!([{
                "filter_id": "control", "name": "Order Date",
                "target_field": "yr:Order Date:ok", "operator": "equals",
                "values": [], "scope": "page", "target_visual_ids": ["bar"],
                "is_interactive_slicer": interactive
            }]);
            let ir = CanonicalIr::parse(
                &document["semantic"],
                &document["presentation"],
                &interaction,
            )
            .unwrap();
            query(&compile_render_plan(&ir).unwrap())
        };
        let expected = query(&compile_render_plan(&ir).unwrap());
        assert!(expected.is_object());
        assert_eq!(compile(true), expected);
        assert!(compile(false).is_null());
    }

    #[test]
    fn a_stored_slicer_with_every_interaction_off_filters_nothing() {
        let (document, _) = fixture();
        let filters = |behavior: &str| {
            let mut interaction = document["interaction"].clone();
            let page = &mut interaction["pages"][0];
            page["cross_filters"] = json!([{
                "rule_id": "x", "source_visual_id": "slicer", "behavior": behavior,
                "target_visual_ids": ["bar", "notes", "hidden"]
            }]);
            page["filters"] = json!([{
                "filter_id": "slicer", "name": "Region", "target_field": "Stores.Región",
                "operator": "equals", "values": ["Norte"], "scope": "page",
                "target_visual_ids": [], "is_interactive_slicer": true
            }]);
            let ir = CanonicalIr::parse(
                &document["semantic"],
                &document["presentation"],
                &interaction,
            )
            .unwrap();
            let plan = compile_render_plan(&ir).unwrap();
            let bar = items(&plan, "visuals")
                .iter()
                .find(|visual| text(visual, "name") == "bar")
                .unwrap();
            items(&bar["query"], "filters").len()
        };
        assert_eq!(filters("none"), 1);
        assert_eq!(filters("filter"), 2);
    }

    #[test]
    fn context_filters_stay_marked_in_the_stored_plan() {
        let (mut document, _) = fixture();
        document["semantic"]["filters"][0]["context"] = json!(true);
        let ir = CanonicalIr::parse(
            &document["semantic"],
            &document["presentation"],
            &document["interaction"],
        )
        .unwrap();
        let plan = compile_render_plan(&ir).unwrap();
        let detail = items(&plan, "visuals")
            .iter()
            .find(|visual| text(visual, "name") == "detail")
            .unwrap();
        assert_eq!(detail["query"]["filters"][0]["context"], true, "{detail}");
        assert!(!document["plan"].to_string().contains("\"context\""));
    }

    #[test]
    fn slicers_never_filter_visuals_that_their_table_does_not_reach() {
        let (_, ir) = fixture();
        let plan = compile_render_plan(&ir).unwrap();
        let names: Vec<&str> = items(&plan, "interactions")
            .iter()
            .map(|rule| text(rule, "name"))
            .collect();
        assert_eq!(names, ["x->bar", "dr", "n"]);
    }
}
