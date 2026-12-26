use crate::filters::{
    aggregate_wrapper, native_filter_semantics, normalize_queryref, queryref_column,
    unapplied_filter_card,
};
use crate::py::{
    Fail, NULL, Res, Tables, Work, as_float, ci_get, float_value, int_value, py_eq, py_str, reject,
    strip, trunc_int_text, truthy, type_name, value_error,
};
use crate::query::{Binding, Cond, Interaction, Lookup, VisualView, snapshot};
use crate::request::{Node, Request};
use serde_json::{Map, Value, json};
use std::collections::{BTreeSet, HashMap, HashSet};
mod visibility;
mod visuals;
use visibility::{Toggles, Trigger, actions, authored_hidden, page_id, toggles};
use visuals::{deneb, readable_title, shape, source_role};

pub struct Output {
    pub presentation: Value,
    pub interaction: Value,
    pub body: Value,
    pub notes: Vec<String>,
}

const PBIR_VISUAL_KIND: [(&str, &str); 54] = [
    ("multiRowCard", "multi_row_card"),
    ("shape", "shape"),
    ("basicShape", "shape"),
    ("listSlicer", "slicer"),
    ("textSlicer", "slicer"),
    ("aiNarratives", "text_box"),
    ("pageNavigator", "custom_visual"),
    ("bookmarkNavigator", "custom_visual"),
    ("scorecard", "custom_visual"),
    ("rdlVisual", "custom_visual"),
    ("pythonVisual", "custom_visual"),
    ("scriptVisual", "custom_visual"),
    ("decompositionTreeVisual", "decomposition_tree"),
    ("keyDriversVisual", "key_influencers"),
    ("qnaVisual", "qna"),
    ("barChart", "bar"),
    ("clusteredBarChart", "bar"),
    ("stackedBarChart", "stacked_bar"),
    ("hundredPercentStackedBarChart", "percent_stacked_bar"),
    ("columnChart", "column"),
    ("clusteredColumnChart", "column"),
    ("stackedColumnChart", "stacked_column"),
    ("hundredPercentStackedColumnChart", "percent_stacked_column"),
    ("lineChart", "line"),
    ("stackedLineChart", "line"),
    ("ribbonChart", "ribbon"),
    ("areaChart", "area"),
    ("stackedAreaChart", "stacked_area"),
    ("hundredPercentStackedAreaChart", "percent_stacked_area"),
    ("pieChart", "pie"),
    ("donutChart", "donut"),
    ("treemap", "treemap"),
    ("funnel", "funnel"),
    ("waterfallChart", "waterfall"),
    ("lineStackedColumnComboChart", "combo"),
    ("lineClusteredColumnComboChart", "combo"),
    ("filledMap", "map"),
    ("scatterChart", "scatter"),
    ("card", "card"),
    ("cardVisual", "card"),
    ("kpi", "kpi"),
    ("gauge", "gauge"),
    ("tableEx", "table"),
    ("matrix", "matrix"),
    ("pivotTable", "matrix"),
    ("map", "map"),
    ("azureMap", "map"),
    ("esriVisual", "map"),
    ("shapeMap", "map"),
    ("textbox", "text_box"),
    ("text", "text_box"),
    ("image", "image"),
    ("slicer", "slicer"),
    ("advancedSlicerVisual", "slicer"),
];

const KIND_TO_INTENT: [(&str, &str); 44] = [
    ("percent_stacked_area", "percent_stacked_area"),
    ("multi_row_card", "multi_row_card"),
    ("shape", "shape"),
    ("circle_view", "circle_view"),
    ("density", "density"),
    ("radar", "radar"),
    ("sankey", "sankey"),
    ("word_cloud", "word_cloud"),
    ("sunburst", "sunburst"),
    ("polygon", "polygon"),
    ("bullet", "bullet"),
    ("box_plot", "box_plot"),
    ("gantt", "gantt"),
    ("heatmap", "heatmap"),
    ("histogram", "histogram"),
    ("lollipop", "lollipop"),
    ("packed_bubbles", "packed_bubbles"),
    ("pareto", "pareto"),
    ("image", "image"),
    ("bar", "bar"),
    ("stacked_bar", "stacked_bar"),
    ("percent_stacked_bar", "percent_stacked_bar"),
    ("column", "column"),
    ("stacked_column", "stacked_column"),
    ("percent_stacked_column", "percent_stacked_column"),
    ("line", "line"),
    ("area", "area"),
    ("stacked_area", "stacked_area"),
    ("ribbon", "ribbon"),
    ("pie", "pie"),
    ("donut", "donut"),
    ("treemap", "treemap"),
    ("funnel", "funnel"),
    ("waterfall", "waterfall"),
    ("combo", "combo"),
    ("scatter", "scatter"),
    ("map", "map"),
    ("kpi", "kpi_card"),
    ("card", "kpi_card"),
    ("gauge", "gauge"),
    ("table", "table"),
    ("matrix", "pivot_matrix"),
    ("text_box", "text_box"),
    ("slicer", "slicer_filter"),
];

const PROJECTION_ROLE: [(&str, &str); 27] = [
    ("category", "x_axis"),
    ("axis", "x_axis"),
    ("x", "x_axis"),
    ("y", "y_axis"),
    ("values", "value"),
    ("value", "value"),
    ("data", "value"),
    ("series", "series"),
    ("legend", "color"),
    ("color", "color"),
    ("colorsaturation", "color"),
    ("saturation", "color"),
    ("tooltips", "tooltip"),
    ("tooltip", "tooltip"),
    ("size", "size"),
    ("radius", "size"),
    ("rows", "row"),
    ("columns", "column"),
    ("indicator", "value"),
    ("trendline", "x_axis"),
    ("group", "x_axis"),
    ("location", "x_axis"),
    ("y2", "comparison_metric"),
    ("table", "value"),
    ("analyze", "value"),
    ("target", "target_metric"),
    ("explainby", "x_axis"),
];

const FIELD_ROLES: [&str; 19] = [
    "target_metric",
    "detail",
    "path",
    "small_multiple",
    "play",
    "min",
    "max",
    "x_axis",
    "y_axis",
    "value",
    "series",
    "color",
    "size",
    "label",
    "tooltip",
    "row",
    "column",
    "filter_target",
    "comparison_metric",
];

const LIMITS: [&str; 4] = [
    "Power BI DAX is not executed in the RenderPlan; out-of-subset DAX is preserved verbatim as opaque semantic metric or field expressions.",
    "Slicer cross-filtering reflects the Power BI default page scope; edited visual interactions inside raw_payload are not yet interpreted.",
    "Categorical filter literal values are extracted best-effort; the raw filter object is always preserved in 'raw_filters_preserved'.",
    "The plan carries no row data nor executable connections.",
];

const AI_VISUAL_TYPES: [&str; 3] = ["keyDriversVisual", "decompositionTreeVisual", "qnaVisual"];
const AI_VISUAL_REASON: &str = "Power BI AI visual has no reproducible query translation";

fn lookup_pair(table: &[(&'static str, &'static str)], key: &str) -> Option<&'static str> {
    table
        .iter()
        .find(|(name, _)| *name == key)
        .map(|(_, value)| *value)
}

fn is_bar(kind: &str) -> bool {
    matches!(kind, "bar" | "stacked_bar" | "percent_stacked_bar")
}

fn family(name: &str) -> Option<&'static str> {
    let token = name.to_ascii_lowercase();
    [
        ("sankey", "sankey"),
        ("wordcloud", "word_cloud"),
        ("radar", "radar"),
        ("sunburst", "sunburst"),
        ("histogram", "histogram"),
        ("boxandwhisker", "box_plot"),
        ("boxwhisker", "box_plot"),
        ("boxplot", "box_plot"),
        ("bullet", "bullet"),
        ("gantt", "gantt"),
        ("chiclet", "slicer"),
        ("timeline", "slicer"),
        ("hierarchyslicer", "slicer"),
        ("textfilter", "slicer"),
        ("tornado", "bar"),
        ("chord", "sankey"),
        ("aster", "donut"),
        ("donut", "donut"),
        ("waterfall", "waterfall"),
        ("zebrabiwaterfall", "waterfall"),
        ("zebrawaterfall", "waterfall"),
        ("zebrabicharts", "waterfall"),
        ("pulse", "line"),
        ("playaxis", "slicer"),
        ("infographic", "column"),
        ("tableheatmap", "heatmap"),
        ("dualkpi", "multi_row_card"),
        ("lineargauge", "gauge"),
        ("dotplot", "lollipop"),
        ("synopticpanel", "heatmap"),
        ("cardbrowser", "multi_row_card"),
        ("powerapps", "custom_visual"),
        ("powerautomate", "custom_visual"),
        ("flowvisual", "custom_visual"),
        ("deneb", "custom_visual"),
        ("betadeneb", "custom_visual"),
    ]
    .into_iter()
    .find_map(|(prefix, kind)| token.starts_with(prefix).then_some(kind))
}

fn visual_kind(visual_type: &str) -> String {
    let token = strip(visual_type);
    match lookup_pair(&PBIR_VISUAL_KIND, token).or_else(|| family(token)) {
        Some(kind) => kind.to_owned(),
        None if token.is_empty() => "custom_visual".to_owned(),
        None => token.to_owned(),
    }
}

fn field_tokens(identities: &[(String, String)]) -> HashMap<String, Vec<(String, String)>> {
    let mut tokens: HashMap<String, Vec<(String, String)>> = HashMap::new();
    for (entity, name) in identities {
        let qualified = format!("{entity}.{name}");
        tokens
            .entry(name.clone())
            .or_default()
            .push((entity.clone(), name.clone()));
        if qualified != *name {
            tokens
                .entry(qualified)
                .or_default()
                .push((entity.clone(), name.clone()));
        }
    }
    tokens
}

type HierarchyColumns = HashMap<Vec<String>, Option<(String, String)>>;

struct Tokens {
    tokens: HashMap<String, Vec<(String, String)>>,
    shadows: HashSet<String>,
    levels: HierarchyColumns,
}

fn hierarchy_columns(request: &Request) -> HierarchyColumns {
    let nodes = &request.nodes;
    let mut resolved = HierarchyColumns::new();
    for (key, entity, field) in &request.variation_levels {
        resolved.insert(key.clone(), Some((entity.clone(), field.clone())));
    }
    for table in nodes.iter().filter(|node| node.tag == "table") {
        for kid in &table.kids {
            let hierarchy = &nodes[*kid];
            if hierarchy.tag != "hierarchy" {
                continue;
            }
            for (level, column) in hierarchy.level_columns.iter().flatten() {
                let key = vec![table.name.clone(), hierarchy.name.clone(), level.clone()];
                let column = column
                    .clone()
                    .filter(|column| !column.is_empty() && !resolved.contains_key(&key))
                    .map(|column| (table.name.clone(), column));
                resolved.insert(key, column);
            }
        }
    }
    resolved
}

impl Tokens {
    fn binding(&self, entity: &str, name: &str) -> Res<String> {
        self.resolve(entity, name, false)
    }

    fn resolve(&self, entity: &str, name: &str, qualify_shadowed: bool) -> Res<String> {
        let qualified = format!("{entity}.{name}");
        let intended = [(entity.to_owned(), name.to_owned())];
        if (self.shadows.contains(name) && !qualify_shadowed)
            || self.shadows.contains(&qualified)
            || self.tokens.get(&qualified).map(Vec::as_slice) != Some(&intended[..])
        {
            return Err(value_error(
                "Unsupported PBIR projection: ambiguous or implicit measure column (ambiguous or shadowed field token)",
            ));
        }
        if !self.shadows.contains(name)
            && self.tokens.get(name).map(Vec::as_slice) == Some(&intended[..])
        {
            Ok(name.to_owned())
        } else {
            Ok(qualified)
        }
    }
}

fn visual_query(raw: Option<&Value>) -> Option<&Map<String, Value>> {
    raw?.as_object()?
        .get("visual")?
        .as_object()?
        .get("query")?
        .as_object()
}

fn has_explicit_sort(definition: &Value) -> bool {
    !(definition.is_null()
        || definition.as_object().is_some_and(|map| {
            map.len() == 1 && map.get("isDefaultSort") == Some(&Value::Bool(true))
        }))
}

fn projection_items(bucket: &Value, strict: bool) -> Res<&[Value]> {
    let Some(bucket) = bucket.as_object() else {
        return if strict {
            reject("unexpected_pbir_shape")
        } else {
            Ok(&[])
        };
    };
    match bucket.get("projections") {
        None if strict => Err(Fail::Py {
            class: "KeyError",
            message: "projections".to_owned(),
        }),
        None => Ok(&[]),
        Some(Value::Array(items)) => Ok(items),
        Some(Value::Object(_) | Value::String(_)) => Ok(&[]),
        Some(_) => reject("unexpected_pbir_shape"),
    }
}

fn query_state_fields(raw: Option<&Value>) -> Res<Vec<Option<&Value>>> {
    let Some(state) = visual_query(raw).and_then(|query| query.get("queryState")) else {
        return Ok(Vec::new());
    };
    let Some(state) = state.as_object() else {
        return Ok(Vec::new());
    };
    let mut fields = Vec::new();
    for bucket in state.values() {
        if !bucket.is_object() {
            continue;
        }
        for item in projection_items(bucket, false)? {
            if let Some(item) = item.as_object() {
                fields.push(item.get("field"));
            }
        }
    }
    Ok(fields)
}

fn sorted_column(field: &Value) -> Option<(&str, &str)> {
    let mut field = field;
    if let Some(aggregated) = field.get("Aggregation") {
        field = &aggregated["Expression"];
    }
    let body = field.get("Column").or_else(|| field.get("Measure"))?;
    Some((
        body["Expression"]["SourceRef"]["Entity"].as_str()?,
        body["Property"].as_str()?,
    ))
}

fn is_not_shown(field: &Value, shown: &[Option<&Value>]) -> bool {
    sorted_column(field).is_some_and(|sorted| {
        shown.iter().all(|other| {
            other
                .and_then(sorted_column)
                .is_some_and(|other| other != sorted)
        })
    })
}

const PBIR_AGGREGATES: [&str; 6] = ["sum", "avg", "count_distinct", "min", "max", "count"];

fn pbir_aggregate(field: &Value) -> Res<Option<&'static str>> {
    let Some(body) = field.as_object().and_then(|map| map.get("Aggregation")) else {
        return Ok(None);
    };
    match body
        .get("Function")
        .and_then(Value::as_u64)
        .and_then(|code| usize::try_from(code).ok())
        .and_then(|code| PBIR_AGGREGATES.get(code).copied())
    {
        Some(operation) => Ok(Some(operation)),
        None => reject("unexpected_pbir_shape"),
    }
}

fn source_entity(value: Option<&Value>) -> Option<&str> {
    value
        .and_then(|value| value.get("SourceRef"))
        .and_then(|value| value.get("Entity"))
        .and_then(Value::as_str)
}

fn pbir_reference(field: &Value, tokens: &Tokens) -> Res<String> {
    let Some((kind, body)) = field.as_object().and_then(|map| map.iter().next()) else {
        return reject("unexpected_pbir_shape");
    };
    if kind == "HierarchyLevel" {
        let hierarchy = body
            .get("Expression")
            .and_then(|value| value.get("Hierarchy"));
        let owner = hierarchy.and_then(|value| value.get("Expression"));
        let variation = owner.and_then(|value| value.get("PropertyVariationSource"));
        let name = hierarchy
            .and_then(|value| value.get("Hierarchy"))
            .and_then(Value::as_str);
        let level = body.get("Level").and_then(Value::as_str);
        let key: Vec<&str> = match (source_entity(owner), variation, name, level) {
            (Some(entity), _, Some(name), Some(level)) => vec![entity, name, level],
            (None, Some(variation), Some(name), Some(level)) => {
                let entity = source_entity(variation.get("Expression"));
                let column = variation.get("Property").and_then(Value::as_str);
                let label = variation.get("Name").and_then(Value::as_str);
                let (Some(entity), Some(column), Some(label)) = (entity, column, label) else {
                    return reject("unexpected_pbir_shape");
                };
                vec![entity, column, label, name, level]
            }
            _ => return reject("unexpected_pbir_shape"),
        };
        let key: Vec<String> = key.into_iter().map(str::to_owned).collect();
        let Some(Some((entity, column))) = tokens.levels.get(&key) else {
            return Err(value_error(
                "Unsupported PBIR projection: HierarchyLevel has no declared physical column",
            ));
        };
        return Ok(format!("field:{}", tokens.resolve(entity, column, true)?));
    }
    let aggregated = kind == "Aggregation";
    let body = if aggregated {
        let Some(column) = body.get("Expression").and_then(|value| value.get("Column")) else {
            return reject("unexpected_pbir_shape");
        };
        column
    } else {
        body
    };
    let Some(name) = body.get("Property").and_then(Value::as_str) else {
        return reject("unexpected_pbir_shape");
    };
    if kind == "Measure" {
        return Ok(format!("measure:{name}"));
    }
    let entity = body
        .get("Expression")
        .and_then(|v| v.get("SourceRef"))
        .and_then(|v| v.get("Entity"))
        .and_then(Value::as_str);
    let Some(entity) = entity else {
        return reject("unexpected_pbir_shape");
    };
    Ok(format!(
        "field:{}",
        tokens.resolve(entity, name, aggregated || kind == "Column")?
    ))
}

type PbirBinding = (String, String, Option<&'static str>);

fn pbir_bindings(raw: Option<&Value>, tokens: &Tokens) -> Res<Option<Vec<PbirBinding>>> {
    let Some(state) = visual_query(raw).and_then(|query| query.get("queryState")) else {
        return Ok(None);
    };
    let Some(state) = state.as_object().filter(|map| !map.is_empty()) else {
        return Ok(None);
    };
    let mut pairs = Vec::new();
    for (role, bucket) in state {
        for item in projection_items(bucket, true)? {
            let Some(field) = item.as_object().and_then(|map| map.get("field")) else {
                return reject("unexpected_pbir_shape");
            };
            pairs.push((
                role.clone(),
                pbir_reference(field, tokens)?,
                pbir_aggregate(field)?,
            ));
        }
    }
    Ok(Some(pairs))
}

fn group_ref_targets(raw: Option<&Value>) -> Res<Vec<Option<(String, String)>>> {
    let mut targets = Vec::new();
    for projected in query_state_fields(raw)?.into_iter().flatten() {
        let Some(body) = projected.as_object().and_then(|map| map.get("GroupRef")) else {
            continue;
        };
        let mut entity = Some(body);
        for key in ["Expression", "SourceRef", "Entity"] {
            entity = entity.and_then(|v| v.as_object()).and_then(|m| m.get(key));
        }
        let name = body.as_object().and_then(|m| m.get("Property"));
        targets.push(
            match (entity.and_then(Value::as_str), name.and_then(Value::as_str)) {
                (Some(entity), Some(name)) => Some((entity.to_owned(), name.to_owned())),
                _ => None,
            },
        );
    }
    Ok(targets)
}

fn projection_role(role: &str, kind: &str) -> Option<&'static str> {
    match role {
        "target" if kind == "key_influencers" => Some("value"),
        "source" | "from" | "origin" | "category1" | "sourcecategory" if kind == "sankey" => {
            Some("row")
        }
        "destination" | "target" | "to" | "category2" | "destinationcategory"
            if kind == "sankey" =>
        {
            Some("column")
        }
        "weight" | "width" | "link" | "count" if kind == "sankey" => Some("value"),
        "group" | "category" | "categories" | "path" | "levels" | "nodes" | "hierarchy"
            if kind == "sunburst" =>
        {
            Some("row")
        }
        "measure" | "values" | "size" | "weight" if kind == "sunburst" => Some("value"),
        "category" | "word" | "words" | "text" | "group" if kind == "word_cloud" => Some("x_axis"),
        "frequency" | "count" | "weight" | "size" | "values" if kind == "word_cloud" => {
            Some("value")
        }
        "y" | "measure" | "measures" | "values" if kind == "radar" => Some("value"),
        "task" | "tasks" | "category" | "parent" if kind == "gantt" => Some("row"),
        "start" | "startdate" | "date" if kind == "gantt" => Some("x_axis"),
        "duration" | "length" if kind == "gantt" => Some("size"),
        "end" | "enddate" if kind == "gantt" => Some("comparison_metric"),
        "resource" | "legend" if kind == "gantt" => Some("color"),
        "category" | "rows" | "group" | "source" if kind == "heatmap" => Some("row"),
        "columns" | "destination" | "series" if kind == "heatmap" => Some("column"),
        "y" | "measure" | "values" | "value" | "weight" if kind == "heatmap" => Some("color"),
        "category" | "categories" | "group" if kind == "donut" => Some("color"),
        "y" | "measure" | "values" | "weight" if kind == "donut" => Some("value"),
        "values" | "value" | "measure" | "actual"
            if matches!(
                kind,
                "box_plot" | "bullet" | "lollipop" | "column" | "line" | "waterfall"
            ) =>
        {
            Some("y_axis")
        }
        "values" | "value" | "measure" if kind == "bar" => Some("x_axis"),
        "categories" | "group" if kind == "bar" => Some("y_axis"),
        "field" | "date" | "time" | "hierarchy" | "selection" | "category" | "categories"
        | "values" | "value" | "data" | "text"
            if kind == "slicer" =>
        {
            Some("filter_target")
        }
        "y" | "measure" | "measures" | "fields" if matches!(kind, "card" | "multi_row_card") => {
            Some("value")
        }
        "category" if kind == "scatter" => Some("detail"),
        "gradient" if kind == "scatter" => Some("tooltip"),
        "minimum" | "minvalue" | "min" => Some("min"),
        "maximum" | "maxvalue" | "max" => Some("max"),
        "targetvalue" | "targetvalues" | "goals" | "goal" => Some("target_metric"),
        "trend" | "trendaxis" | "categories" | "date" => Some("x_axis"),
        "breakdown" => Some("series"),
        "smallmultiple" | "smallmultiples" | "smallmultiplesaxis" => Some("small_multiple"),
        "play" | "playaxis" => Some("play"),
        "details" | "detail" => Some("detail"),
        "dataset" | "measure" | "measures" | "actual" | "weight" | "frequency" => Some("value"),
        "latitude" if kind == "map" => Some("row"),
        "longitude" if kind == "map" => Some("column"),
        "category" | "axis" if is_bar(kind) => Some("y_axis"),
        "y" if is_bar(kind) => Some("x_axis"),
        _ => lookup_pair(&PROJECTION_ROLE, role),
    }
}

#[test]
fn only_a_sort_by_a_field_outside_the_visual_is_dropped() {
    let column = |entity: &str, name: &str| json!({"Column":{"Expression":{"SourceRef":{"Entity":entity}},"Property":name}});
    let sum = |field: Value| json!({"Aggregation":{"Expression":field,"Function":0}});
    let (state, amount) = (column("Geo", "State"), column("Sales", "Amount"));
    let total = sum(amount.clone());
    let shown = [Some(&state), Some(&total)];
    assert!(is_not_shown(&sum(column("Old sales", "Amount")), &shown));
    assert!(is_not_shown(&column("Geo", "City"), &shown));
    assert!(!is_not_shown(&amount, &shown));
    assert!(!is_not_shown(&json!({"GroupRef":{}}), &shown));
    let level = json!({"HierarchyLevel":{}});
    assert!(!is_not_shown(&column("Geo", "City"), &[Some(&level)]));
}

#[test]
fn combo_line_values_and_native_kinds_keep_their_fidelity() {
    assert_eq!(projection_role("y2", "combo"), Some("comparison_metric"));
    assert_eq!(projection_role("y", "combo"), Some("y_axis"));
    assert_eq!(projection_role("target", "key_influencers"), Some("value"));
    assert_eq!(projection_role("gradient", "scatter"), Some("tooltip"));
    assert_eq!(projection_role("gradient", "bar"), None);
    assert!(FIELD_ROLES.contains(&"comparison_metric"));
    for (visual_type, kind) in [
        ("funnel", "funnel"),
        ("ribbonChart", "ribbon"),
        ("stackedAreaChart", "stacked_area"),
        ("hundredPercentStackedAreaChart", "percent_stacked_area"),
        ("lineClusteredColumnComboChart", "combo"),
    ] {
        assert_eq!(visual_kind(visual_type), kind);
        assert_eq!(lookup_pair(&KIND_TO_INTENT, kind), Some(kind));
    }
}

fn add_role(roles: &mut Vec<(String, String)>, role: &str, value: &str) {
    let mut key = role.to_owned();
    let mut index = 1;
    while roles.iter().any(|(existing, _)| *existing == key) {
        index += 1;
        key = format!("{role}_{index}");
    }
    roles.push((key, value.to_owned()));
}

struct Geometry {
    x: f64,
    y: f64,
    width: f64,
    height: f64,
    z_index: String,
    hidden: bool,
}

impl Geometry {
    fn to_spec_json(&self) -> Value {
        let mut out = json!({
            "x": float_value(self.x),
            "y": float_value(self.y),
            "width": float_value(self.width),
            "height": float_value(self.height),
            "z_index": int_value(&self.z_index),
            "layout_mode": "tiled"
        });
        if self.hidden {
            out["visibility"] = json!("hidden");
        }
        out
    }

    fn to_presentation_json(&self) -> Value {
        json!({
            "x": float_value(self.x),
            "y": float_value(self.y),
            "width": float_value(self.width),
            "height": float_value(self.height),
            "z_index": int_value(&self.z_index),
            "layout_mode": "tiled",
            "padding": [float_value(0.0), float_value(0.0), float_value(0.0), float_value(0.0)]
        })
    }
}

fn geometry(raw: Option<&Value>, hidden: bool) -> Res<Geometry> {
    let empty = Map::new();
    let mut source = &empty;
    if let Some(Value::Object(raw)) = raw {
        let payload = raw
            .get("visual_container")
            .and_then(Value::as_object)
            .unwrap_or(raw);
        source = payload
            .get("position")
            .and_then(Value::as_object)
            .unwrap_or(payload);
    }
    let number = |key: &str| -> Res<f64> {
        match source.get(key) {
            Some(value) => Ok(as_float(value)?.unwrap_or(0.0)),
            None => Ok(0.0),
        }
    };
    let z_value = source
        .get("z")
        .or_else(|| source.get("zIndex"))
        .or_else(|| source.get("tabOrder"));
    let z_float = match z_value {
        Some(value) => as_float(value)?.unwrap_or(0.0),
        None => 0.0,
    };
    let truncated = z_float.trunc();
    let z_index = if truncated <= 0.0 {
        "0".to_owned()
    } else {
        trunc_int_text(truncated)
    };
    Ok(Geometry {
        x: number("x")?,
        y: number("y")?,
        width: number("width")?,
        height: number("height")?,
        z_index,
        hidden,
    })
}

fn theme() -> Value {
    json!({
        "font_family": "Segoe UI, sans-serif",
        "font_size_pt": float_value(10.0),
        "primary_color": "#111827",
        "background_color": "#FFFFFF",
        "card_background_color": "#FFFFFF",
        "text_color": "#1F2937",
        "color_palette": ["#2563EB", "#10B981", "#F59E0B", "#EF4444", "#8B5CF6"],
        "border_color": "#E5E7EB",
        "border_width_px": float_value(0.0),
        "border_radius_px": float_value(0.0),
        "shadow_enabled": false
    })
}

fn accessibility() -> Value {
    json!({
        "alt_text": "",
        "aria_label": "",
        "tab_index": 0,
        "screen_reader_summary": "",
        "high_contrast_aware": true
    })
}

struct SortKey {
    reference: String,
    direction: &'static str,
    measure: Option<String>,
}

#[derive(Clone)]
struct PresBinding {
    slot: usize,
    binding_id: String,
    field_name: String,
    role: &'static str,
    format_string: Option<String>,
    sort_order: Option<&'static str>,
    aggregation: Option<&'static str>,
}

const SHARED_FORMAT_KINDS: &[&str] = &[
    "area",
    "bar",
    "column",
    "combo",
    "donut",
    "line",
    "lollipop",
    "matrix",
    "percent_stacked_bar",
    "percent_stacked_column",
    "pie",
    "ribbon",
    "scatter",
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
    "stacked_area",
    "stacked_bar",
    "stacked_column",
    "table",
    "treemap",
    "waterfall",
    "map",
    "gauge",
    "funnel",
];

fn named_format(format: &str) -> String {
    if format.trim().eq_ignore_ascii_case("whole number") {
        "0".to_owned()
    } else {
        format.to_owned()
    }
}

fn visual_format(
    bindings: &[PresBinding],
    kind: &str,
    metric_names: &HashSet<&str>,
) -> Option<String> {
    if kind == "key_influencers" {
        return bindings
            .iter()
            .find(|b| b.role == "value")
            .and_then(|b| b.format_string.clone());
    }
    if matches!(kind, "card" | "kpi" | "decomposition_tree") {
        return ["value", "y_axis", "label"].iter().find_map(|role| {
            bindings
                .iter()
                .find(|binding| binding.role == *role && binding.format_string.is_some())
                .and_then(|binding| binding.format_string.clone())
        });
    }
    if !SHARED_FORMAT_KINDS.contains(&kind) {
        return None;
    }
    let mut formats = BTreeSet::new();
    let mut quantities = BTreeSet::new();
    let mut formatted = BTreeSet::new();
    for binding in bindings {
        let aggregation = binding.aggregation.unwrap_or("");
        let counted = matches!(aggregation, "count" | "count_distinct");
        if !counted
            && !matches!(aggregation, "sum" | "avg" | "min" | "max" | "median")
            && (!aggregation.is_empty() || !metric_names.contains(binding.field_name.as_str()))
        {
            continue;
        }
        let key = (binding.field_name.as_str(), aggregation);
        quantities.insert(key);
        if let Some(format) = binding.format_string.as_deref().filter(|_| !counted) {
            formats.insert(format);
            formatted.insert(key);
        }
    }
    if formats.len() != 1 || quantities != formatted {
        return None;
    }
    formats.into_iter().next().map(str::to_owned)
}

#[derive(Clone)]
struct PresVisual {
    visual_id: String,
    intent: &'static str,
    title: String,
    geometry: Value,
    hidden: bool,
    revealed: bool,
    bindings: Vec<PresBinding>,
    properties: Map<String, Value>,
}

#[derive(Default)]
struct VisualBindings {
    roles: Vec<(String, String)>,
    aggregates: Vec<Option<&'static str>>,
}

fn role_base(role: &str) -> &str {
    match role.rsplit_once('_') {
        Some((base, suffix))
            if !suffix.is_empty() && suffix.chars().all(|c| c.is_ascii_digit()) =>
        {
            base
        }
        _ => role,
    }
}

fn stacks_measures(bound: &VisualBindings, axis: &str) -> bool {
    bound
        .roles
        .iter()
        .enumerate()
        .filter(|(index, (role, reference))| {
            role_base(role) == axis
                && (reference.starts_with("measure:")
                    || bound.aggregates.get(*index).copied().flatten().is_some())
        })
        .count()
        > 1
}

fn add_trend_sort(
    keys: &mut Vec<SortKey>,
    bound: &VisualBindings,
    measure: &str,
    direction: &'static str,
) {
    let axis = bound
        .roles
        .iter()
        .find(|(role, reference)| role == "x_axis" && reference.starts_with("field:"));
    if let Some((_, reference)) = axis
        && !keys.iter().any(|key| key.reference == *reference)
    {
        keys.push(SortKey {
            reference: reference.clone(),
            direction,
            measure: Some(format!("measure:{measure}")),
        });
    }
}

fn style_literal<'a>(raw: &'a Value, object: &str, property: &str) -> Option<&'a str> {
    raw["pbix_style"][format!("{object}.{property}")]
        .as_str()
        .or_else(|| {
            raw["visual"]["objects"][object][0]["properties"][property]["expr"]["Literal"]["Value"]
                .as_str()
        })
}

fn slicer_style(native: &str, raw: &Value) -> Option<&'static str> {
    if native == "advancedSlicerVisual" || native.starts_with("ChicletSlicer") {
        return Some("buttons");
    }
    if native == "listSlicer" {
        return Some("list");
    }
    if native != "slicer" {
        return None;
    }
    match style_literal(raw, "data", "mode")? {
        "'Dropdown'" => Some("dropdown"),
        "'Between'" | "'Before'" | "'After'" => Some("range"),
        "'Basic'" if style_literal(raw, "general", "orientation") == Some("1D") => Some("buttons"),
        "'Basic'" => Some("list"),
        _ => None,
    }
}

fn display_style(native: &str, raw: &Value) -> Map<String, Value> {
    let mut out = Map::new();
    let flag = |object: &str, property: &str| match style_literal(raw, object, property) {
        Some("true") => Some(true),
        Some("false") => Some(false),
        _ => None,
    };
    if let Some(style) = slicer_style(native, raw) {
        let single = ["singleSelect", "strictSingleSelect"]
            .iter()
            .any(|property| flag("selection", property) == Some(true));
        let mode = match style {
            "range" => "range",
            _ if single => "single",
            _ => "multi",
        };
        out.insert("slicer_style".into(), json!(style));
        out.insert("selection_mode".into(), json!(mode));
    }
    if native == "scatterChart"
        && let Some(shown) = flag("categoryLabels", "show")
    {
        out.insert("show_category_labels".into(), json!(shown));
    }
    if matches!(
        native,
        "lineStackedColumnComboChart" | "lineClusteredColumnComboChart"
    ) {
        let mut axis = Map::new();
        if let Some(shown) = flag("valueAxis", "secShow") {
            axis.insert("show".into(), json!(shown));
        }
        for (key, property) in [("start", "secStart"), ("end", "secEnd")] {
            let number = style_literal(raw, "valueAxis", property)
                .and_then(|text| text.trim_end_matches(['D', 'L', 'M']).parse::<f64>().ok())
                .filter(|number| number.is_finite());
            if let Some(number) = number {
                axis.insert(key.into(), json!(number));
            }
        }
        if !axis.is_empty() {
            out.insert("second_axis".into(), Value::Object(axis));
        }
    }
    out
}

fn keeps_blank_rows(raw: &Value) -> bool {
    ["pbix_blank_groups_omitted", "pbix_empty_items_omitted"]
        .iter()
        .any(|key| raw[*key] == true)
        || raw["visual"]["query"]["queryState"]
            .as_object()
            .is_some_and(|roles| roles.values().any(|role| role["showAll"] == true))
}

fn unsorted_trend(visual: &str) -> String {
    format!(
        "{visual}: the trend is sorted by a measure that cannot be converted; the latest period is shown"
    )
}

fn pbix_sort_keys(order: &Value, bound: &VisualBindings) -> Option<Vec<SortKey>> {
    let items = order.as_array()?;
    let mut keys: Vec<SortKey> = Vec::new();
    for item in items {
        let direction = match item["direction"].as_str()? {
            "asc" => "asc",
            "desc" => "desc",
            _ => return None,
        };
        if let Some(measure) = item["measure"].as_str() {
            add_trend_sort(&mut keys, bound, measure, direction);
            continue;
        }
        let index = usize::try_from(item["index"].as_u64()?).ok()?;
        let reference = &bound.roles.get(index)?.1;
        let aggregate = bound.aggregates.get(index).copied().flatten();
        if bound.roles.iter().enumerate().any(|(other, (_, value))| {
            value == reference && bound.aggregates.get(other).copied().flatten() != aggregate
        }) {
            return None;
        }
        if let Some(key) = keys.iter().find(|key| key.reference == *reference) {
            if key.measure.is_some() {
                continue;
            }
            return None;
        }
        keys.push(SortKey {
            reference: reference.clone(),
            direction,
            measure: None,
        });
    }
    Some(keys)
}

struct Spec {
    name: String,
    kind: String,
    page: String,
    title: String,
    roles: Vec<(String, String)>,
    geometry: Geometry,
    revealed: bool,
    format_string: Option<String>,
}

impl Spec {
    fn undrawn(&self) -> bool {
        self.geometry.hidden && !self.revealed && self.kind != "slicer"
    }

    fn cross_filters(&self) -> bool {
        self.kind != "slicer" && !self.undrawn() && !self.roles.is_empty()
    }
}

struct Rule {
    rule_id: String,
    source: String,
    targets: Vec<String>,
    behavior: &'static str,
}

struct InteractionSpec {
    name: String,
    source: String,
    target: String,
    kind: &'static str,
    data_role: String,
}

enum Action {
    Navigation {
        kind: &'static str,
        target: Option<String>,
        parameters: Value,
    },
    Drillthrough {
        target: String,
        levels: Vec<String>,
    },
}

struct InteractionPage {
    page_id: String,
    conditions: Vec<Cond>,
    rules: Vec<Rule>,
    navigations: Vec<Value>,
    drills: Vec<Value>,
}

const DRILLTHROUGH_FIELD_UNAVAILABLE: &str = "drillthrough field is unavailable";

struct PageParts {
    page_id: String,
    name: String,
    width: f64,
    height: f64,
    visuals: Vec<PresVisual>,
}

struct Compiler<'a> {
    request: &'a Request,
    tables: &'a Tables,
    work: &'a mut Work,
    notes: Vec<String>,
    tokens: Tokens,
    metric_names: HashSet<&'a str>,
    measures: HashMap<&'a str, &'a str>,
    field_names: HashSet<&'a str>,
    metric_formats: HashMap<String, String>,
    sort_columns: HashMap<String, String>,
    sortable: HashSet<String>,
    field_expressions: HashMap<(&'a str, &'a str), Option<usize>>,
    blocked: HashMap<String, &'static str>,
    preserved: Vec<Value>,
}

impl<'a> Compiler<'a> {
    fn node(&self, index: usize) -> &'a Node {
        &self.request.nodes[index]
    }

    fn children_of(&self, index: usize, kind: &str) -> Vec<usize> {
        self.node(index)
            .kids
            .iter()
            .copied()
            .filter(|kid| self.node(*kid).kind == kind)
            .collect()
    }

    fn executable(&mut self, expr: Option<usize>) -> Res<bool> {
        let Some(root) = expr else {
            return Ok(false);
        };
        let arena = &self.request.model.arena;
        let mut pending = vec![root];
        while let Some(index) = pending.pop() {
            self.work.tick()?;
            if arena[index].kind == "opaque" {
                return Ok(false);
            }
            pending.extend(arena[index].kids.iter().copied());
        }
        Ok(true)
    }

    fn sortable_measure(&mut self, name: &str) -> Res<bool> {
        let request = self.request;
        let model = &request.model;
        let mut pending = vec![name];
        let mut seen = HashSet::new();
        while let Some(name) = pending.pop() {
            if !seen.insert(name) {
                continue;
            }
            let Some(metric) = model.metrics.iter().find(|metric| metric.name == name) else {
                return Ok(false);
            };
            if !self.executable(Some(metric.expr))? {
                return Ok(false);
            }
            let mut nodes = vec![metric.expr];
            while let Some(index) = nodes.pop() {
                let node = &model.arena[index];
                if node.kind == "measure_ref" {
                    pending.push(&node.name);
                }
                nodes.extend(node.kids.iter().copied());
            }
        }
        Ok(true)
    }

    fn drop_unconverted_tooltips(
        &mut self,
        bound: &mut VisualBindings,
        sort_keys: &[SortKey],
        visual: &str,
    ) -> Res<()> {
        let mut index = 0;
        while index < bound.roles.len() {
            let (role, reference) = &bound.roles[index];
            let measure = reference.strip_prefix("measure:").filter(|_| {
                role_base(role) == "tooltip"
                    && !sort_keys.iter().any(|key| key.reference == *reference)
            });
            if let Some(measure) = measure
                && !self.sortable_measure(measure)?
            {
                self.notes.push(format!(
                    "{visual}: the tooltip measure {measure} cannot be converted and is left out"
                ));
                bound.roles.remove(index);
                if index < bound.aggregates.len() {
                    bound.aggregates.remove(index);
                }
                continue;
            }
            index += 1;
        }
        Ok(())
    }

    fn trend_sorts(&mut self, order: &Value, visual: &str) -> Res<Value> {
        let mut kept = Vec::new();
        for item in order.as_array().into_iter().flatten() {
            if let Some(measure) = item["measure"].as_str()
                && !self.sortable_measure(measure)?
            {
                self.notes.push(unsorted_trend(visual));
                continue;
            }
            kept.push(item.clone());
        }
        Ok(if order.is_array() {
            Value::Array(kept)
        } else {
            order.clone()
        })
    }

    fn resolve_projection_ref(&self, name: &str) -> Option<String> {
        let clean = strip(name);
        if clean.is_empty() {
            None
        } else if self.metric_names.contains(clean) {
            Some(format!("measure:{clean}"))
        } else if self.field_names.contains(clean) {
            Some(format!("field:{clean}"))
        } else {
            None
        }
    }

    fn aggregated_projection(
        &self,
        reference: &str,
        declared: Option<&'static str>,
    ) -> Res<Option<(String, Option<&'static str>)>> {
        let Some((wrapper, body)) = aggregate_wrapper(reference, self.tables)? else {
            return Ok(None);
        };
        let aggregate = Some(declared.unwrap_or(wrapper));
        if let Some((entity, name)) = queryref_column(body)
            && self.measures.get(name.as_str()) != Some(&entity.as_str())
            && let Ok(token) = self.tokens.resolve(&entity, &name, true)
        {
            return Ok(Some((format!("field:{token}"), aggregate)));
        }
        Ok(self
            .resolve_projection_ref(&normalize_queryref(reference, self.tables)?)
            .filter(|resolved| resolved.starts_with("field:"))
            .map(|resolved| (resolved, aggregate)))
    }

    fn legacy_projections(&self, node: &Node) -> Vec<PbirBinding> {
        let mut pairs = Vec::new();
        let Some(Value::Object(projections)) = &node.projections else {
            return pairs;
        };
        for (role, items) in projections {
            let Value::Array(items) = items else {
                continue;
            };
            for item in items {
                let Some(item) = item.as_object() else {
                    continue;
                };
                let first = item.get("queryRef").unwrap_or(&NULL);
                let reference = if truthy(first) {
                    first
                } else {
                    item.get("ref").unwrap_or(&NULL)
                };
                if let Value::String(text) = reference
                    && !strip(text).is_empty()
                {
                    let declared = item.get("aggregation").and_then(|value| {
                        ["sum", "avg", "count_distinct", "min", "max", "count"]
                            .into_iter()
                            .find(|op| value == *op)
                    });
                    pairs.push((role.clone(), text.clone(), declared));
                }
            }
        }
        pairs
    }

    fn pbix_level(&self, item: &Value) -> Option<(&str, &str)> {
        let text = |value: &Value| value.as_str().map(str::to_owned);
        let (entity, hierarchy, level) = (
            text(&item["entity"])?,
            text(&item["hierarchy"])?,
            text(&item["property"])?,
        );
        let key = match (&item["variation"], text(&item["date_table"])) {
            (Value::Null, _) => vec![entity, hierarchy, level],
            (_, Some(table)) => vec![table, hierarchy, level],
            (variation, None) => vec![
                entity,
                text(&variation[0])?,
                text(&variation[1])?,
                hierarchy,
                level,
            ],
        };
        self.tokens
            .levels
            .get(&key)?
            .as_ref()
            .map(|(entity, column)| (entity.as_str(), column.as_str()))
    }

    fn pbix_bindings(&self, items: &[Value], kind: &str, raw: &Value) -> Option<VisualBindings> {
        let mut output = VisualBindings::default();
        for item in items {
            let (entity, name) = if item["kind"] == "HierarchyLevel" {
                self.pbix_level(item)?
            } else {
                (item["entity"].as_str()?, item["property"].as_str()?)
            };
            let role = source_role(&item["role"].as_str()?.to_ascii_lowercase(), kind, raw)?;
            let aggregate = match &item["aggregation"] {
                Value::Null => None,
                value => Some(
                    ["sum", "avg", "count_distinct", "min", "max", "count"]
                        .into_iter()
                        .find(|op| value == *op)?,
                ),
            };
            let reference = match item["kind"].as_str()? {
                "Measure" if aggregate.is_none() && self.measures.get(name) == Some(&entity) => {
                    format!("measure:{name}")
                }
                "Column" | "HierarchyLevel" => {
                    let qualified = format!("{entity}.{name}");
                    let expected = [(entity.to_owned(), name.to_owned())];
                    if self.tokens.shadows.contains(&qualified)
                        || self.tokens.tokens.get(&qualified)?.as_slice() != expected
                    {
                        return None;
                    }
                    let token = if !self.tokens.shadows.contains(name)
                        && self.tokens.tokens.get(name)?.as_slice() == expected
                    {
                        name
                    } else {
                        &qualified
                    };
                    format!("field:{token}")
                }
                _ => return None,
            };
            add_role(&mut output.roles, role, &reference);
            output.aggregates.push(aggregate);
        }
        Some(output)
    }

    fn bindings(
        &mut self,
        node: &Node,
        label: &str,
        kind: &str,
        physical: Option<Vec<PbirBinding>>,
    ) -> Res<VisualBindings> {
        let mut bound = VisualBindings::default();
        let is_physical = physical.is_some();
        let pairs = match physical {
            Some(pairs) => pairs,
            None => self.legacy_projections(node),
        };
        for (role, reference, aggregate) in pairs {
            let role_name = self.tables.lower(&role)?;
            let Some(neutral) = source_role(&role_name, kind, node.raw.as_ref().unwrap_or(&NULL))
            else {
                self.notes.push(format!(
                    "{label}: projection role {} has no neutral mapping; skipped",
                    self.tables.repr(&role)
                ));
                continue;
            };
            let resolved = if is_physical {
                Some((reference.clone(), aggregate))
            } else if let Some(found) = self.aggregated_projection(&reference, aggregate)? {
                Some(found)
            } else {
                self.resolve_projection_ref(&normalize_queryref(&reference, self.tables)?)
                    .map(|resolved| (resolved, None))
            };
            let Some((resolved, aggregate)) = resolved else {
                self.notes.push(format!(
                    "{label}: projection {} -> {} not resolvable against model; skipped",
                    self.tables.repr(&role),
                    self.tables.repr(&reference)
                ));
                continue;
            };
            if !resolved.is_empty()
                && !bound
                    .roles
                    .iter()
                    .zip(&bound.aggregates)
                    .any(|((key, existing), op)| {
                        (key == neutral || key.starts_with(&format!("{neutral}_")))
                            && existing == &resolved
                            && *op == aggregate
                    })
            {
                add_role(&mut bound.roles, neutral, &resolved);
                bound.aggregates.push(aggregate);
            }
        }
        Ok(bound)
    }

    fn sort_keys(
        &mut self,
        raw: Option<&Value>,
        bound: &VisualBindings,
        kind: &str,
        label: &str,
    ) -> Res<Option<Vec<SortKey>>> {
        let Some(definition) = visual_query(raw)
            .and_then(|query| query.get("sortDefinition"))
            .filter(|definition| has_explicit_sort(definition))
        else {
            if is_bar(kind) {
                self.notes.push(format!(
                    "{label}: Power BI implicit sort is unavailable; input order preserved"
                ));
            }
            return Ok(Some(Vec::new()));
        };
        let fields = query_state_fields(raw)?;
        let items = definition
            .as_object()
            .and_then(|map| map.get("sort"))
            .and_then(Value::as_array);
        let null_item = [Value::Null];
        let entries: &[Value] = items.map_or(&null_item, Vec::as_slice);
        let mut keys: Vec<SortKey> = Vec::new();
        for item in entries {
            self.work.tick()?;
            let item_map = item.as_object();
            let field = item_map.and_then(|map| map.get("field"));
            let direction = item_map
                .and_then(|map| map.get("direction"))
                .and_then(Value::as_str);
            let reference_kind = field
                .and_then(Value::as_object)
                .filter(|map| map.len() == 1)
                .and_then(|map| map.keys().next())
                .and_then(|key| match key.as_str() {
                    "Aggregation" | "Column" | "GroupRef" | "HierarchyLevel" => Some("field"),
                    "Measure" => Some("measure"),
                    _ => None,
                });
            let valid = match (field, direction, reference_kind) {
                (Some(field), Some("Ascending" | "Descending"), Some(_)) => {
                    field.is_object() && fields.iter().any(|f| f.is_some_and(|f| py_eq(field, f)))
                }
                _ => false,
            };
            let unsupported = format!(
                "{label}: unsupported PBIR sort preserved in SourceAST; no partial order applied"
            );
            if direction.is_some_and(|name| matches!(name, "Ascending" | "Descending"))
                && field.is_some_and(|field| is_not_shown(field, &fields))
            {
                if kind == "kpi"
                    && let Some(field) = field.filter(|field| field.get("Measure").is_some())
                    && let Some(measure) =
                        pbir_reference(field, &self.tokens)?.strip_prefix("measure:")
                {
                    if !self.sortable_measure(measure)? {
                        self.notes.push(unsorted_trend(label));
                        continue;
                    }
                    let ascending = direction == Some("Ascending");
                    add_trend_sort(
                        &mut keys,
                        bound,
                        measure,
                        if ascending { "asc" } else { "desc" },
                    );
                    continue;
                }
                self.notes.push(format!(
                    "{label}: a sort by a field that is not in the visual is not applied"
                ));
                continue;
            }
            if !valid {
                self.notes.push(unsupported);
                return Ok(None);
            }
            let (Some(field), Some(direction)) = (field, direction) else {
                return reject("internal_sort_state");
            };
            let reference = pbir_reference(field, &self.tokens)?;
            let aggregate = pbir_aggregate(field)?;
            let mut matched = bound
                .roles
                .iter()
                .zip(&bound.aggregates)
                .filter(|((_, value), _)| *value == reference)
                .map(|(_, op)| *op)
                .peekable();
            if matched.peek().is_none() || !matched.all(|op| op == aggregate) {
                self.notes.push(unsupported);
                return Ok(None);
            }
            if keys
                .iter()
                .any(|key| key.measure.is_some() && key.reference == reference)
            {
                continue;
            }
            keys.push(SortKey {
                reference,
                direction: if direction == "Ascending" {
                    "asc"
                } else {
                    "desc"
                },
                measure: None,
            });
        }
        let mut identities: HashSet<(bool, &str)> = HashSet::new();
        for key in &keys {
            let (kind, name) = key.reference.split_once(':').unwrap_or(("", ""));
            identities.insert((kind == "measure", name));
        }
        if identities.len() != keys.len() {
            self.notes.push(format!(
                "{label}: repeated PBIR sort key preserved in SourceAST; no partial order applied"
            ));
            return Ok(None);
        }
        Ok(Some(keys))
    }

    fn presentation_visual(
        &self,
        spec: &Spec,
        pbir_type: &str,
        sort_keys: &[SortKey],
        has_query: bool,
        aggregates: &[Option<&'static str>],
    ) -> Res<PresVisual> {
        let intent = lookup_pair(&KIND_TO_INTENT, &spec.kind).unwrap_or("custom_visual");
        let mut sort_by_ref: HashMap<&str, (usize, &SortKey)> = if has_query {
            sort_keys
                .iter()
                .enumerate()
                .map(|(index, key)| (key.reference.as_str(), (index, key)))
                .collect()
        } else {
            HashMap::new()
        };
        let default_priority = if has_query { sort_keys.len() } else { 0 };
        let mut bindings: Vec<(usize, PresBinding)> = Vec::new();
        let mut hidden_sorts = Map::new();
        let arranged = has_query && !AI_VISUAL_TYPES.contains(&pbir_type);
        let groups = |index: usize, reference: &str| {
            reference.starts_with("field:") && aggregates.get(index).copied().flatten().is_none()
        };
        let ranked = |index: usize, reference: &str| {
            arranged && groups(index, reference) && self.sortable.contains(reference)
        };
        let orders_axes = arranged
            && sort_keys.is_empty()
            && (spec.kind == "matrix"
                || spec
                    .roles
                    .iter()
                    .enumerate()
                    .any(|(index, (_, reference))| ranked(index, reference)));
        let mut placed: HashSet<&str> = sort_by_ref.keys().copied().collect();
        for (index, (role, reference)) in spec.roles.iter().enumerate() {
            let mut field_role = FIELD_ROLES
                .iter()
                .find(|name| **name == role.as_str())
                .copied();
            if field_role.is_none()
                && let Some((base, suffix)) = role.rsplit_once('_')
                && !suffix.is_empty()
                && suffix.chars().all(|c| c.is_ascii_digit())
            {
                field_role = FIELD_ROLES.iter().find(|name| **name == base).copied();
            }
            let Some(field_role) = field_role else {
                continue;
            };
            let field_name = reference
                .split_once(':')
                .map_or(reference.as_str(), |(_, tail)| tail);
            if field_name.is_empty() {
                return Err(value_error("field_name must be a non-empty string"));
            }
            let (mut priority, mut sort_order, measure) = sort_by_ref
                .remove(reference.as_str())
                .map_or((default_priority, None, None), |(position, key)| {
                    (position, Some(key.direction), key.measure.as_ref())
                });
            let binding_id = format!("{}::{role}_{index}", spec.name);
            let aggregation = aggregates.get(index).copied().flatten();
            let on_axis = matches!(field_role, "x_axis" | "y_axis" | "row");
            let documented = has_query
                && sort_keys.is_empty()
                && matches!(role.as_str(), "x_axis" | "column")
                && aggregation.is_none()
                && self.sort_columns.contains_key(reference);
            if (documented
                || ranked(index, reference)
                || (orders_axes && on_axis && groups(index, reference)))
                && placed.insert(reference)
            {
                sort_order = Some("asc");
                priority += usize::from(!on_axis);
            }
            if let Some(measure) = measure {
                hidden_sorts.insert(binding_id.clone(), Value::String(measure.clone()));
            } else if sort_order.is_some()
                && aggregation.is_none()
                && let Some(target) = self.sort_columns.get(reference)
            {
                hidden_sorts.insert(binding_id.clone(), Value::String(target.clone()));
            }
            bindings.push((
                priority,
                PresBinding {
                    slot: index,
                    binding_id,
                    field_name: field_name.to_owned(),
                    role: field_role,
                    format_string: self
                        .metric_formats
                        .get(reference)
                        .filter(|text| !text.is_empty())
                        .cloned(),
                    sort_order,
                    aggregation,
                },
            ));
        }
        bindings.sort_by_key(|(priority, _)| *priority);
        let mut properties = Map::new();
        if !pbir_type.is_empty() {
            properties.insert(
                "pbir_visual_type".to_owned(),
                Value::String(pbir_type.to_owned()),
            );
        }
        if !hidden_sorts.is_empty() {
            properties.insert("sort_by_columns".to_owned(), Value::Object(hidden_sorts));
        }
        Ok(PresVisual {
            visual_id: spec.name.clone(),
            intent,
            title: spec.title.clone(),
            geometry: spec.geometry.to_presentation_json(),
            hidden: spec.geometry.hidden,
            revealed: spec.revealed,
            bindings: bindings.into_iter().map(|(_, binding)| binding).collect(),
            properties,
        })
    }

    fn lower_action(
        &self,
        action: &Value,
        page_ids: &HashSet<String>,
        trigger: Trigger,
        toggles: &Toggles,
    ) -> Result<Action, String> {
        if let Some(reason) = action.get("reason").and_then(Value::as_str) {
            return Err(reason.to_owned());
        }
        let target = action
            .get("target_page")
            .and_then(Value::as_str)
            .map(str::to_owned);
        let known = target.as_ref().is_some_and(|page| page_ids.contains(page));
        match action.get("kind").and_then(Value::as_str) {
            Some("back") => Ok(Action::Navigation {
                kind: "back",
                target: None,
                parameters: json!({}),
            }),
            Some("page") if known => Ok(Action::Navigation {
                kind: "page_nav",
                target,
                parameters: json!({}),
            }),
            Some("bookmark") if target.is_none() || known => {
                let mut parameters = toggles.parameters(trigger)?;
                if let Some(label) = action.get("label").filter(|label| label.is_string()) {
                    parameters["label"] = label.clone();
                }
                Ok(Action::Navigation {
                    kind: "bookmark",
                    target,
                    parameters,
                })
            }
            Some("drillthrough") if known => {
                let mut levels: Vec<String> = Vec::new();
                let fields = action
                    .get("fields")
                    .and_then(Value::as_array)
                    .map(Vec::as_slice)
                    .unwrap_or_default();
                for field in fields {
                    let (Some(entity), Some(property)) = (
                        field.get("entity").and_then(Value::as_str),
                        field.get("property").and_then(Value::as_str),
                    ) else {
                        return Err(DRILLTHROUGH_FIELD_UNAVAILABLE.to_owned());
                    };
                    let token = self
                        .tokens
                        .binding(entity, property)
                        .map_err(|_| DRILLTHROUGH_FIELD_UNAVAILABLE.to_owned())?;
                    if !levels.contains(&token) {
                        levels.push(token);
                    }
                }
                if levels.is_empty() {
                    return Err(DRILLTHROUGH_FIELD_UNAVAILABLE.to_owned());
                }
                Ok(Action::Drillthrough {
                    target: target.unwrap_or_default(),
                    levels,
                })
            }
            Some("page" | "bookmark" | "drillthrough") => {
                Err("target page is unavailable".to_owned())
            }
            _ => Err("action kind is unsupported".to_owned()),
        }
    }

    fn truthy_text(&self, value: &Value) -> Res<String> {
        if truthy(value) {
            py_str(value)
        } else {
            Ok(String::new())
        }
    }

    fn cross_filter_rules(
        &mut self,
        page: &Node,
        page_id: &str,
        native_to_neutral: &HashMap<String, String>,
    ) -> Res<Vec<Rule>> {
        let mut rules = Vec::new();
        let Some(raw) = page.raw.as_ref().and_then(Value::as_object) else {
            return Ok(rules);
        };
        let Some(items) = ci_get(raw, "visualInteractions", self.tables)?.as_array() else {
            return Ok(rules);
        };
        let prefix = format!("page {}", self.tables.repr(page_id));
        for (index, item) in items.iter().enumerate() {
            let Some(item) = item.as_object() else {
                self.notes.push(format!(
                    "{prefix}: visualInteraction[{index}] is not an object; preserved raw"
                ));
                continue;
            };
            let source_native =
                strip(&self.truthy_text(ci_get(item, "source", self.tables)?)?).to_owned();
            let target_native =
                strip(&self.truthy_text(ci_get(item, "target", self.tables)?)?).to_owned();
            let type_token =
                strip(&self.truthy_text(ci_get(item, "type", self.tables)?)?).to_owned();
            if source_native.is_empty() || target_native.is_empty() {
                self.notes.push(format!(
                    "{prefix}: visualInteraction[{index}] lacks source/target; preserved raw"
                ));
                continue;
            }
            let (Some(source), Some(target)) = (
                native_to_neutral.get(&source_native),
                native_to_neutral.get(&target_native),
            ) else {
                self.notes.push(format!(
                    "{prefix}: visualInteraction[{index}] references unknown visual; preserved raw"
                ));
                continue;
            };
            let folded = self.tables.casefold(&type_token)?;
            if folded == "default" {
                self.notes.push(format!(
                    "{prefix}: visualInteraction[{index}] uses PBIR Default semantics; preserved raw"
                ));
                continue;
            }
            let behavior = match folded.as_str() {
                "datafilter" => "filter",
                "highlightfilter" => "highlight",
                "nofilter" => "none",
                _ => {
                    self.notes.push(format!(
                        "{prefix}: visualInteraction[{index}] type {} unsupported; preserved raw",
                        self.tables.repr(&type_token)
                    ));
                    continue;
                }
            };
            rules.push(Rule {
                rule_id: format!("{page_id}::pbir_interaction_{index}"),
                source: source.clone(),
                targets: vec![target.clone()],
                behavior,
            });
        }
        Ok(rules)
    }

    fn filter_conditions(
        &mut self,
        node: &Node,
        scope: &'static str,
        target_visual_ids: Vec<String>,
        interactive: bool,
        filter_id: Option<&str>,
    ) -> Res<Option<Vec<Cond>>> {
        let empty = Map::new();
        let raw = node
            .raw
            .as_ref()
            .and_then(Value::as_object)
            .unwrap_or(&empty);
        let mut chosen: Option<Value> = None;
        for key in ["displayName", "name", "filterId"] {
            let candidate = ci_get(raw, key, self.tables)?;
            if truthy(candidate) {
                chosen = Some(candidate.clone());
                break;
            }
        }
        let name_value = chosen.unwrap_or_else(|| {
            Value::String(if node.name.is_empty() {
                node.id.clone()
            } else {
                node.name.clone()
            })
        });
        let name = py_str(&name_value)?;
        let name_repr = match &name_value {
            Value::String(text) => self.tables.repr(text),
            _ => name.clone(),
        };
        if unapplied_filter_card(raw, self.tables)? {
            return Ok(Some(Vec::new()));
        }
        let semantics_list = native_filter_semantics(raw, self.tables, self.work)?;
        let Some(semantics_list) = semantics_list else {
            self.notes.push(format!(
                "filter {name_repr}: raw predicate preserved; no exact InteractionIR operator"
            ));
            return Ok(None);
        };
        let base_id = match filter_id {
            Some(id) if !id.is_empty() => id.to_owned(),
            _ => node.id.clone(),
        };
        if base_id.is_empty() {
            return Err(value_error("filter_id must be a non-empty string"));
        }
        let multi = semantics_list.len() > 1;
        let mut conditions = Vec::with_capacity(semantics_list.len());
        for (idx, semantics) in semantics_list.into_iter().enumerate() {
            let target = semantics.clause_target;
            if target.is_empty() {
                return Err(value_error("target_field must be a non-empty string"));
            }
            if let Some(bad) = semantics
                .values
                .iter()
                .find(|value| matches!(value, Value::Array(_) | Value::Object(_)))
            {
                return Err(value_error(format!(
                    "filter condition values must contain scalars, got {}",
                    type_name(bad)
                )));
            }
            let entry_id = if multi {
                format!("{base_id}::{idx}")
            } else {
                base_id.clone()
            };
            conditions.push(Cond {
                filter_id: entry_id,
                name: name.clone(),
                target_field: target,
                operator: semantics.operator.to_owned(),
                values: semantics.values,
                scope,
                target_visual_ids: target_visual_ids.clone(),
                interactive,
                inert: false,
            });
        }
        Ok(Some(conditions))
    }

    fn record_raw(
        &mut self,
        node: &Node,
        node_index: usize,
        page_id: &str,
        visual_id: Option<&str>,
    ) {
        if !matches!(node.raw, Some(Value::Object(_))) {
            return;
        }
        let mut entry = Map::new();
        entry.insert("page_id".to_owned(), Value::String(page_id.to_owned()));
        if let Some(visual_id) = visual_id {
            entry.insert("visual_id".to_owned(), Value::String(visual_id.to_owned()));
        }
        entry.insert("raw_node".to_owned(), json!(node_index));
        self.preserved.push(Value::Object(entry));
    }
}

fn cond_json(condition: &Cond) -> Value {
    json!({
        "filter_id": condition.filter_id,
        "name": condition.name,
        "target_field": condition.target_field,
        "operator": condition.operator,
        "values": condition.values,
        "scope": condition.scope,
        "target_visual_ids": condition.target_visual_ids,
        "is_interactive_slicer": condition.interactive
    })
}

fn rule_json(rule: &Rule) -> Value {
    json!({
        "rule_id": rule.rule_id,
        "source_visual_id": rule.source,
        "target_visual_ids": rule.targets,
        "behavior": rule.behavior,
        "bidirectional": false
    })
}

fn presentation_visual_json(visual: &PresVisual, reason: Option<&str>) -> Value {
    let bindings: Vec<Value> = visual
        .bindings
        .iter()
        .map(|binding| {
            json!({
                "binding_id": binding.binding_id,
                "field_name": binding.field_name,
                "role": binding.role,
                "aggregation": binding.aggregation,
                "format_string": binding.format_string,
                "display_name": null,
                "sort_order": binding.sort_order
            })
        })
        .collect();
    let mut properties = visual.properties.clone();
    if visual.revealed {
        properties.insert("shown_by_action".to_owned(), Value::Bool(true));
    }
    if let Some(reason) = reason {
        properties.insert(
            "query_unavailable_reason".to_owned(),
            Value::String(reason.to_owned()),
        );
    }
    json!({
        "visual_id": visual.visual_id,
        "intent": visual.intent,
        "title": visual.title,
        "subtitle": "",
        "geometry": visual.geometry,
        "bindings": bindings,
        "style": theme(),
        "accessibility": accessibility(),
        "is_visible": !visual.hidden,
        "properties": properties
    })
}

fn interaction_json(spec: &InteractionSpec) -> Value {
    json!({
        "name": spec.name,
        "source": spec.source,
        "target": spec.target,
        "kind": spec.kind,
        "data_role": spec.data_role,
        "values": []
    })
}

fn first_duplicate<'a>(values: impl Iterator<Item = &'a str>) -> Option<&'a str> {
    let mut seen = HashSet::new();
    values.into_iter().find(|value| !seen.insert(*value))
}

pub fn compile(request: &Request, work: &mut Work) -> Res<Output> {
    let model = &request.model;
    let tables = &request.tables;
    let identities: Vec<(String, String)> = model
        .entities
        .iter()
        .flat_map(|entity| {
            entity
                .fields
                .iter()
                .map(|item| (entity.name.clone(), item.name.clone()))
        })
        .collect();
    let mut shadows: HashSet<String> = model.metrics.iter().map(|m| m.name.clone()).collect();
    shadows.extend(model.parameters.iter().cloned());
    let mut compiler = Compiler {
        request,
        tables,
        work,
        notes: request.semantic_notes.clone(),
        tokens: Tokens {
            tokens: field_tokens(&identities),
            shadows,
            levels: hierarchy_columns(request),
        },
        metric_names: model.metrics.iter().map(|m| m.name.as_str()).collect(),
        measures: HashMap::new(),
        field_names: model
            .entities
            .iter()
            .flat_map(|e| e.fields.iter().map(|f| f.name.as_str()))
            .collect(),
        metric_formats: model
            .metrics
            .iter()
            .map(|m| {
                (
                    format!("measure:{}", m.name),
                    named_format(&m.format_string),
                )
            })
            .collect(),
        sort_columns: HashMap::new(),
        sortable: HashSet::new(),
        field_expressions: model
            .entities
            .iter()
            .flat_map(|e| {
                e.fields
                    .iter()
                    .map(|f| ((e.name.as_str(), f.name.as_str()), f.expr))
            })
            .collect(),
        blocked: HashMap::new(),
        preserved: Vec::new(),
    };
    for table in &request.nodes {
        compiler.work.tick()?;
        if table.tag != "table" {
            continue;
        }
        for kid in &table.kids {
            let column = &request.nodes[*kid];
            if column.tag == "measure" && compiler.metric_names.contains(column.name.as_str()) {
                compiler
                    .measures
                    .entry(&column.name)
                    .and_modify(|owner| *owner = "")
                    .or_insert(&table.name);
            }
            if !matches!(column.tag.as_str(), "column" | "calculated_column") {
                continue;
            }
            if let Some(sort_by) = &column.sort_by
                && let Ok(token) = compiler.tokens.resolve(&table.name, &column.name, true)
                && let Ok(target) = compiler.tokens.resolve(&table.name, sort_by, true)
            {
                let reference = format!("field:{token}");
                let known = compiler
                    .field_expressions
                    .get(&(table.name.as_str(), sort_by.as_str()))
                    .copied();
                if let Some(expr) = known
                    && (expr.is_none() || compiler.executable(expr)?)
                {
                    compiler.sortable.insert(reference.clone());
                }
                compiler.sort_columns.insert(reference, target);
            }
            let Some(format) = &column.format else {
                continue;
            };
            if let Ok(token) = compiler.tokens.resolve(&table.name, &column.name, true) {
                compiler
                    .metric_formats
                    .insert(format!("field:{token}"), named_format(format));
            }
        }
    }
    for metric in &model.metrics {
        compiler
            .measures
            .entry(&metric.name)
            .or_insert(&metric.entity);
    }
    let mut page_indices = Vec::new();
    let mut filter_indices = Vec::new();
    for (index, node) in request.nodes.iter().enumerate() {
        if node.kind == "page" && node.tag == "page" {
            page_indices.push(index);
        }
        if node.kind == "filter" && node.tag == "filter" {
            filter_indices.push(index);
        }
        if node.tag == "security_role" {
            compiler.notes.push(format!(
                "source security role {} requires explicit RLS translation review; it is preserved in SourceAST and not lowered as a report filter",
                tables.repr(&node.name)
            ));
        }
    }
    let mut specs: Vec<Spec> = Vec::new();
    let mut interactions: Vec<InteractionSpec> = Vec::new();
    let mut pages: Vec<PageParts> = Vec::new();
    let mut interaction_pages: Vec<InteractionPage> = Vec::new();
    let mut subtree_filters: HashSet<usize> = HashSet::new();
    let page_ids: HashSet<String> = page_indices
        .iter()
        .map(|index| page_id(compiler.node(*index)).to_owned())
        .collect();
    let toggles = toggles(request, &page_indices, compiler.work)?;
    for page_index in &page_indices {
        let page = compiler.node(*page_index);
        compiler.work.tick()?;
        let page_id = page_id(page).to_owned();
        let mut page_visual_names: Vec<String> = Vec::new();
        let mut page_visuals: Vec<PresVisual> = Vec::new();
        let mut page_nodes: Vec<(usize, String, String, usize, Vec<SortKey>)> = Vec::new();
        let mut native_to_neutral: HashMap<String, String> = HashMap::new();
        let siblings = compiler.children_of(*page_index, "visual");
        let groups: HashMap<&str, &Value> = siblings
            .iter()
            .map(|index| compiler.node(*index))
            .filter_map(|node| Some((node.visual_id.as_str(), node.raw.as_ref()?)))
            .collect();
        for visual_index in siblings {
            let node = compiler.node(visual_index);
            compiler.work.tick()?;
            let pbir_type = node.visual_type.clone();
            let native_id = node.visual_id.clone();
            let visual_name = format!("{page_id}::{native_id}");
            native_to_neutral.insert(native_id.clone(), visual_name.clone());
            let mut kind = visual_kind(&pbir_type);
            let raw = node.raw.as_ref();
            let payload = raw.unwrap_or(&NULL);
            let unknown = lookup_pair(&PBIR_VISUAL_KIND, &pbir_type).is_none()
                && family(&pbir_type).is_none();
            if unknown
                && (payload["pbix_bindings"].is_array()
                    || visual_query(raw).is_some()
                    || node.projections.is_some())
            {
                kind = "custom_visual".into();
            }
            if !pbir_type.is_empty() && unknown {
                compiler.notes.push(format!(
                    "{visual_name}: PBIR visualType {} has no direct neutral kind; preserved as an unsupported intent",
                    tables.repr(&pbir_type)
                ));
            }
            let pbix = raw
                .and_then(|r| r.get("pbix_bindings"))
                .and_then(Value::as_array);
            let mut bound = if matches!(kind.as_str(), "shape" | "text_box") {
                VisualBindings::default()
            } else if let Some(items) = pbix {
                let bound = compiler
                    .pbix_bindings(items, &kind, payload)
                    .unwrap_or_default();
                if bound.roles.is_empty() {
                    compiler.blocked.insert(
                        visual_name.clone(),
                        "PBIX projections unavailable for this model",
                    );
                    compiler.notes.push(format!(
                        "{visual_name}: PBIX projections unavailable for this model"
                    ));
                }
                bound
            } else {
                let physical = pbir_bindings(raw, &compiler.tokens)?;
                compiler.bindings(node, &visual_name, &kind, physical)?
            };
            let mut broken = false;
            for target in group_ref_targets(raw)? {
                let expr = target
                    .as_ref()
                    .and_then(|(entity, name)| {
                        compiler
                            .field_expressions
                            .get(&(entity.as_str(), name.as_str()))
                            .copied()
                    })
                    .flatten();
                if target.is_none() || !compiler.executable(expr)? {
                    broken = true;
                    break;
                }
            }
            if broken {
                compiler.notes.push(format!(
                    "{visual_name}: PBIR GroupRef target has no executable grouping expression; visual bindings unavailable"
                ));
                bound.roles.clear();
                bound.aggregates.clear();
            }
            if pbir_type == "cardVisual"
                && bound
                    .roles
                    .iter()
                    .filter(|(k, _)| k == "value" || k.starts_with("value_"))
                    .count()
                    > 1
            {
                kind = "multi_row_card".into();
            }
            let has_legend = bound.roles.iter().any(|(role, reference)| {
                matches!(role.as_str(), "series" | "color") && reference.starts_with("field:")
            });
            match pbir_type.as_str() {
                "barChart" if has_legend || stacks_measures(&bound, "x_axis") => {
                    kind = "stacked_bar".into()
                }
                "columnChart" if has_legend || stacks_measures(&bound, "y_axis") => {
                    kind = "stacked_column".into();
                }
                _ => {}
            }
            let custom = deneb(&pbir_type, payload, &mut bound.roles);
            if custom.is_some() {
                kind = "custom_visual".into();
            }
            let mut title = node.name.clone();
            if pbir_type == "aiNarratives" && (title.is_empty() || title == pbir_type) {
                kind = "custom_visual".into();
            }
            if kind == "custom_visual" && (title.is_empty() || title == pbir_type) {
                title = readable_title(&pbir_type);
            }
            if kind == "shape" {
                title.clear();
            }
            let sort_keys = if pbix.is_some() {
                let order = raw.and_then(|r| r.get("pbix_order_by"));
                match order {
                    Some(order) if !bound.roles.is_empty() => {
                        let order = compiler.trend_sorts(order, &visual_name)?;
                        pbix_sort_keys(&order, &bound).unwrap_or_else(|| {
                            compiler.notes.push(format!(
                                "{visual_name}: unsupported PBIX sort preserved in SourceAST; no partial order applied"
                            ));
                            compiler.blocked.insert(
                                visual_name.clone(),
                                "source sort has no exact query translation",
                            );
                            Vec::new()
                        })
                    }
                    None if is_bar(&kind) => {
                        compiler.notes.push(format!(
                            "{visual_name}: Power BI implicit sort is unavailable; input order preserved"
                        ));
                        Vec::new()
                    }
                    _ => Vec::new(),
                }
            } else {
                compiler
                    .sort_keys(raw, &bound, &kind, &visual_name)?
                    .unwrap_or_else(|| {
                        compiler.blocked.insert(
                            visual_name.clone(),
                            "source sort has no exact query translation",
                        );
                        Vec::new()
                    })
            };
            compiler.drop_unconverted_tooltips(&mut bound, &sort_keys, &visual_name)?;
            let VisualBindings { roles, aggregates } = bound;
            let has_query = !roles.is_empty();
            if has_query && model.name.is_empty() {
                return Err(value_error("from_datasource es obligatorio"));
            }
            let mut spec = Spec {
                name: visual_name.clone(),
                kind: kind.clone(),
                page: page_id.clone(),
                title,
                roles,
                geometry: geometry(raw, authored_hidden(payload, &groups))?,
                revealed: toggles.reveals(&visual_name),
                format_string: None,
            };
            let mut presentation = compiler.presentation_visual(
                &spec,
                &pbir_type,
                &sort_keys,
                has_query,
                &aggregates,
            )?;
            if kind == "shape" {
                presentation
                    .properties
                    .insert("shape".into(), shape(payload));
            }
            if let Some(spec) = custom {
                presentation
                    .properties
                    .insert("custom_visual_spec".into(), spec);
            }
            if pbir_type == "image"
                && let Some(image) = raw.and_then(|raw| raw.get("dashboard_image"))
            {
                presentation
                    .properties
                    .insert("image".into(), image.clone());
            }
            let style = raw.map_or_else(Map::new, |raw| display_style(&pbir_type, raw));
            if !style.is_empty() {
                presentation
                    .properties
                    .insert("display_style".into(), Value::Object(style));
            }
            if raw.is_some_and(keeps_blank_rows) {
                presentation
                    .properties
                    .insert("keep_blank_rows".into(), json!(true));
            }
            let analysis = AI_VISUAL_TYPES.contains(&pbir_type.as_str());
            if pbir_type == "keyDriversVisual"
                && let Some(raw) = raw
                && let Some([item]) = raw["visual"]["objects"]["keyDrivers"]
                    .as_array()
                    .map(Vec::as_slice)
                && let Some(props) = item.get("properties")
                && props.get("numericTargetSelectedKind").is_none()
                && let Some(value) = props["targetValue"]["expr"]["Literal"]["Value"].as_str()
                && let Some(label) = value
                    .strip_prefix("'''")
                    .and_then(|v| v.strip_suffix("'''"))
                && (1..=256).contains(&label.chars().count())
            {
                presentation
                    .properties
                    .insert("analysis_target".into(), json!(label.replace("''", "'")));
            }
            if analysis
                && (kind == "qna"
                    || !["value", "x_axis"]
                        .iter()
                        .all(|role| spec.roles.iter().any(|(key, _)| key == role)))
            {
                compiler
                    .blocked
                    .insert(visual_name.clone(), AI_VISUAL_REASON);
            } else if has_query && !analysis {
                presentation
                    .properties
                    .extend(dataviz_render_plan::data_reduction(
                        &pbir_type,
                        &spec.roles,
                        &aggregates,
                        raw.and_then(|r| r.get("pbix_data_reduction")),
                        !sort_keys.is_empty(),
                    ));
            }
            if raw.and_then(|raw| raw["pbix_query_shape_unsupported"].as_bool()) == Some(true) {
                compiler.blocked.insert(
                    visual_name.clone(),
                    "PBIX query requires hidden projections or unsupported grouping semantics",
                );
            }
            for (key, note) in [
                (
                    "pbix_blank_groups_omitted",
                    "groups whose suppressed measure is blank are omitted",
                ),
                ("pbix_empty_items_omitted", "items without data are omitted"),
                (
                    "pbix_overlay_omitted",
                    "forecast and anomaly overlays are omitted; the source series is unchanged",
                ),
            ] {
                if raw.and_then(|raw| raw[key].as_bool()) == Some(true) {
                    compiler.notes.push(format!("{visual_name}: {note}"));
                }
            }
            if kind == "scatter"
                && raw
                    .and_then(|raw| raw["pbix_bindings"].as_array())
                    .is_some_and(|items| items.iter().any(|item| item["role"] == "Gradient"))
            {
                compiler.notes.push(format!(
                    "{visual_name}: the color saturation value is shown in the tooltip"
                ));
            }
            let mut order: Vec<usize> = presentation
                .bindings
                .iter()
                .map(|binding| binding.slot)
                .collect();
            let placed: HashSet<usize> = order.iter().copied().collect();
            order.extend((0..spec.roles.len()).filter(|slot| !placed.contains(slot)));
            let mut first = HashMap::new();
            for slot in order {
                let op = aggregates.get(slot).copied().flatten();
                let reference = &mut spec.roles[slot].1;
                if *first.entry(reference.clone()).or_insert(op) != op {
                    reference.push_str("__");
                    reference.push_str(op.unwrap_or("value"));
                }
            }
            spec.format_string =
                visual_format(&presentation.bindings, &kind, &compiler.metric_names);
            page_visual_names.push(visual_name.clone());
            page_nodes.push((visual_index, native_id, visual_name, specs.len(), sort_keys));
            specs.push(spec);
            page_visuals.push(presentation);
        }
        let explicit = compiler.cross_filter_rules(page, &page_id, &native_to_neutral)?;
        let mut page_cross: Vec<Rule> = Vec::new();
        for rule in &explicit {
            page_cross.push(Rule {
                rule_id: rule.rule_id.clone(),
                source: rule.source.clone(),
                targets: rule.targets.clone(),
                behavior: rule.behavior,
            });
            if rule.behavior == "none" {
                continue;
            }
            for target in &rule.targets {
                interactions.push(InteractionSpec {
                    name: format!("{}->{target}", rule.rule_id),
                    source: rule.source.clone(),
                    target: target.clone(),
                    kind: rule.behavior,
                    data_role: String::new(),
                });
            }
        }
        for (_, _, visual_name, spec_index, _) in &page_nodes {
            let slicer = &specs[*spec_index];
            if slicer.kind != "slicer" {
                continue;
            }
            let decided: HashSet<&String> = explicit
                .iter()
                .filter(|rule| rule.source == *visual_name)
                .flat_map(|rule| &rule.targets)
                .collect();
            let filter_target = slicer
                .roles
                .iter()
                .find(|(role, _)| role == "filter_target")
                .map(|(_, value)| value.clone())
                .filter(|value| !value.is_empty())
                .or_else(|| {
                    slicer
                        .roles
                        .iter()
                        .find(|(_, value)| value.starts_with("field:"))
                        .map(|(_, value)| value.clone())
                })
                .unwrap_or_default();
            if filter_target.is_empty() {
                continue;
            }
            let targets: Vec<String> = page_visual_names
                .iter()
                .filter(|name| *name != visual_name && !decided.contains(name))
                .cloned()
                .collect();
            if targets.is_empty() {
                continue;
            }
            for target in &targets {
                interactions.push(InteractionSpec {
                    name: format!("{visual_name}->{target}"),
                    source: visual_name.clone(),
                    target: target.clone(),
                    kind: "filter",
                    data_role: filter_target.clone(),
                });
            }
            page_cross.push(Rule {
                rule_id: format!("{visual_name}::cross"),
                source: visual_name.clone(),
                targets,
                behavior: "filter",
            });
            compiler.notes.push(format!(
                "page {}: default slicer->visual cross-filtering applied for {}; no explicit PBIR source rule exists",
                tables.repr(&page_id),
                tables.repr(visual_name)
            ));
        }
        for (_, _, visual_name, spec_index, _) in &page_nodes {
            let chart = &specs[*spec_index];
            if !chart.cross_filters()
                || !chart
                    .roles
                    .iter()
                    .any(|(_, value)| value.starts_with("field:"))
            {
                continue;
            }
            let decided: HashSet<&String> = explicit
                .iter()
                .filter(|rule| rule.source == *visual_name)
                .flat_map(|rule| &rule.targets)
                .collect();
            let targets: Vec<String> = page_nodes
                .iter()
                .filter(|(_, _, name, index, _)| {
                    name != visual_name && !decided.contains(name) && specs[*index].cross_filters()
                })
                .map(|(_, _, name, _, _)| name.clone())
                .collect();
            if targets.is_empty() {
                continue;
            }
            for target in &targets {
                interactions.push(InteractionSpec {
                    name: format!("{visual_name}->{target}"),
                    source: visual_name.clone(),
                    target: target.clone(),
                    kind: "filter",
                    data_role: String::new(),
                });
            }
            page_cross.push(Rule {
                rule_id: format!("{visual_name}::cross"),
                source: visual_name.clone(),
                targets,
                behavior: "filter",
            });
        }
        let mut navigations: Vec<Value> = Vec::new();
        let mut drills: Vec<Value> = Vec::new();
        for (visual_index, _, visual_name, _, _) in &page_nodes {
            let raw = compiler.node(*visual_index).raw.as_ref();
            for (slot, action) in raw.into_iter().flat_map(actions) {
                match compiler.lower_action(action, &page_ids, (*visual_index, slot), &toggles) {
                    Err(reason) => compiler
                        .notes
                        .push(format!("{visual_name}: PBIX action not lowered: {reason}")),
                    Ok(Action::Drillthrough { target, levels }) => drills.push(json!({
                        "drill_id": format!("{visual_name}::drillthrough"),
                        "target_visual_id": visual_name,
                        "hierarchy_levels": levels,
                        "current_level_index": 0,
                        "allow_drill_down": false,
                        "allow_drill_up": false,
                        "drill_through_page_id": target
                    })),
                    Ok(Action::Navigation {
                        kind,
                        target,
                        parameters,
                    }) => {
                        let action_id = if slot == 0 {
                            format!("{visual_name}::action")
                        } else {
                            format!("{visual_name}::bookmark_{slot}")
                        };
                        if kind == "page_nav"
                            && let Some(target) = &target
                        {
                            interactions.push(InteractionSpec {
                                name: action_id.clone(),
                                source: visual_name.clone(),
                                target: target.clone(),
                                kind: "page_navigation",
                                data_role: String::new(),
                            });
                        }
                        navigations.push(json!({
                            "action_id": action_id,
                            "trigger_source_id": visual_name,
                            "kind": kind,
                            "target_page_id": target,
                            "target_url": null,
                            "parameters": parameters
                        }));
                    }
                }
            }
        }
        let mut conditions: Vec<Cond> = Vec::new();
        for filter_index in compiler.children_of(*page_index, "filter") {
            subtree_filters.insert(filter_index);
            let filter_node = compiler.node(filter_index);
            match compiler.filter_conditions(filter_node, "page", Vec::new(), false, None)? {
                Some(lowered) => conditions.extend(lowered),
                None => {
                    for name in &page_visual_names {
                        compiler
                            .blocked
                            .insert(name.clone(), "page filter has no exact query translation");
                    }
                }
            }
            compiler.record_raw(filter_node, filter_index, &page_id, None);
        }
        for (visual_index, _, visual_name, spec_index, _) in &page_nodes {
            let filter_nodes = compiler.children_of(*visual_index, "filter");
            if filter_nodes.is_empty() {
                continue;
            }
            let filter_targets: Vec<String> = page_cross
                .iter()
                .filter(|rule| {
                    specs[*spec_index].kind == "slicer"
                        && rule.source == *visual_name
                        && rule.behavior == "filter"
                })
                .flat_map(|rule| rule.targets.iter().cloned())
                .collect();
            let reaches_nothing = filter_targets.is_empty()
                && page_visual_names.iter().all(|name| {
                    name == visual_name
                        || explicit
                            .iter()
                            .any(|rule| rule.source == *visual_name && rule.targets.contains(name))
                });
            for filter_index in filter_nodes {
                subtree_filters.insert(filter_index);
                let filter_node = compiler.node(filter_index);
                let selection = filter_node
                    .raw
                    .as_ref()
                    .is_some_and(|raw| raw["selection"] == true);
                let lowered = if selection {
                    compiler.filter_conditions(
                        filter_node,
                        "page",
                        filter_targets.clone(),
                        true,
                        Some(visual_name),
                    )?
                } else {
                    compiler.filter_conditions(
                        filter_node,
                        "visual",
                        vec![visual_name.clone()],
                        false,
                        None,
                    )?
                };
                match lowered {
                    Some(mut lowered) => {
                        for condition in &mut lowered {
                            condition.inert = selection && reaches_nothing;
                        }
                        conditions.extend(lowered);
                    }
                    None => {
                        let reason = "visual filter has no exact query translation";
                        if selection {
                            for target in &filter_targets {
                                compiler.blocked.insert(target.clone(), reason);
                            }
                        } else {
                            compiler.blocked.insert(visual_name.clone(), reason);
                        }
                    }
                }
                compiler.record_raw(filter_node, filter_index, &page_id, Some(visual_name));
            }
        }
        if page_id.is_empty() {
            return Err(value_error("page_id must be a non-empty string"));
        }
        pages.push(PageParts {
            page_id: page_id.clone(),
            name: page.name.clone(),
            width: page.width,
            height: page.height,
            visuals: page_visuals,
        });
        interaction_pages.push(InteractionPage {
            page_id,
            conditions,
            rules: page_cross,
            navigations,
            drills,
        });
    }
    let mut global_filters: Vec<Cond> = Vec::new();
    for filter_index in filter_indices {
        if subtree_filters.contains(&filter_index) {
            continue;
        }
        let filter_node = compiler.node(filter_index);
        match compiler.filter_conditions(filter_node, "workbook", Vec::new(), false, None)? {
            Some(lowered) => global_filters.extend(lowered),
            None => {
                let names: Vec<String> = specs.iter().map(|spec| spec.name.clone()).collect();
                for name in names {
                    compiler
                        .blocked
                        .insert(name, "report filter has no exact query translation");
                }
            }
        }
        compiler.record_raw(filter_node, filter_index, "", None);
    }
    let source_json = json!({
        "origin": request.source.origin,
        "artifact_path": request.source.artifact_path,
        "artifact_hash": request.source.artifact_hash,
        "source_ast_schema_version": request.source.schema_version
    });
    let page_values: Vec<Value> = pages
        .iter()
        .map(|page| {
            let visuals: Vec<Value> = page
                .visuals
                .iter()
                .map(|visual| {
                    presentation_visual_json(
                        visual,
                        compiler.blocked.get(&visual.visual_id).copied(),
                    )
                })
                .collect();
            json!({
                "page_id": page.page_id,
                "name": if page.name.is_empty() { page.page_id.clone() } else { page.name.clone() },
                "display_name": page.name,
                "is_hidden": false,
                "width": float_value(page.width),
                "height": float_value(page.height),
                "theme": theme(),
                "accessibility": accessibility(),
                "visuals": visuals,
                "properties": {"page_id": page.page_id}
            })
        })
        .collect();
    if let Some(duplicate) = first_duplicate(pages.iter().map(|page| page.page_id.as_str())) {
        return Err(value_error(format!(
            "Duplicate page_id detected: {}",
            tables.repr(duplicate)
        )));
    }
    for page in &pages {
        if let Some(duplicate) = first_duplicate(page.visuals.iter().map(|v| v.visual_id.as_str()))
        {
            return Err(value_error(format!(
                "Duplicate visual_id {} in page {}",
                tables.repr(duplicate),
                tables.repr(&page.page_id)
            )));
        }
    }
    let presentation = json!({
        "schema_version": "1.0.0",
        "doc_id": request.doc_name,
        "title": request.doc_name,
        "theme": theme(),
        "pages": page_values,
        "metadata": {"origin": request.origin, "source": source_json}
    });
    if let Some(duplicate) = first_duplicate(global_filters.iter().map(|c| c.filter_id.as_str())) {
        return Err(value_error(format!(
            "Duplicate global filter_id detected: {}",
            tables.repr(duplicate)
        )));
    }
    let interaction_page_values: Vec<Value> = interaction_pages
        .iter()
        .map(|page| {
            json!({
                "page_id": page.page_id,
                "selections": [],
                "filters": page.conditions.iter().map(cond_json).collect::<Vec<_>>(),
                "cross_filters": page.rules.iter().map(rule_json).collect::<Vec<_>>(),
                "drills": page.drills,
                "tooltips": [],
                "navigations": page.navigations
            })
        })
        .collect();
    let interaction = json!({
        "schema_version": "1.1.0",
        "doc_id": request.doc_name,
        "global_filters": global_filters.iter().map(cond_json).collect::<Vec<_>>(),
        "pages": interaction_page_values,
        "metadata": {
            "origin": request.origin,
            "source": source_json,
            "raw_filters_preserved": compiler.preserved.len()
        }
    });
    let lookup = Lookup::new(model, tables);
    let page_filters: Vec<(String, Vec<Cond>)> = interaction_pages
        .into_iter()
        .map(|page| (page.page_id, page.conditions))
        .collect();
    let view = Interaction {
        global_filters: &global_filters,
        pages: &page_filters,
    };
    let mut last_by_id: HashMap<&str, &PresVisual> = HashMap::new();
    for visual in pages.iter().flat_map(|page| page.visuals.iter()) {
        last_by_id.insert(visual.visual_id.as_str(), visual);
    }
    let mut resolved: Vec<Value> = Vec::with_capacity(specs.len());
    let undrawn: HashSet<&str> = specs
        .iter()
        .filter(|spec| spec.undrawn())
        .map(|spec| spec.name.as_str())
        .collect();
    interactions.retain(|rule| {
        !undrawn.contains(rule.source.as_str()) && !undrawn.contains(rule.target.as_str())
    });
    for spec in specs
        .iter()
        .filter(|spec| !undrawn.contains(spec.name.as_str()))
    {
        let Some(source) = last_by_id.get(spec.name.as_str()).copied() else {
            return reject("missing_presentation_visual");
        };
        let bindings: Vec<Binding> = source
            .bindings
            .iter()
            .map(|binding| Binding {
                field_name: binding.field_name.clone(),
                role: binding.role,
                sort: binding.sort_order,
                aggregation: binding.aggregation,
                hidden_sort: source
                    .properties
                    .get("sort_by_columns")
                    .and_then(|map| map.get(&binding.binding_id))
                    .and_then(Value::as_str)
                    .map(str::to_owned),
            })
            .collect();
        let visual_view = VisualView {
            native_type: source
                .properties
                .get("pbir_visual_type")
                .and_then(Value::as_str)
                .unwrap_or_default(),
            visual_id: &source.visual_id,
            unavailable: compiler.blocked.contains_key(&source.visual_id),
            bindings: &bindings,
            reduction: source.properties.get("data_reduction"),
            keeps_blank_rows: source.properties.contains_key("keep_blank_rows"),
            limit: source
                .properties
                .get("query_limit")
                .cloned()
                .unwrap_or(Value::Null),
        };
        let query = match snapshot(&lookup, &visual_view, &spec.page, &view, compiler.work) {
            Ok(query) => query,
            Err(Fail::Py {
                class: "ValueError",
                message,
            }) => {
                compiler.notes.push(format!(
                    "{}: executable PBIR query unavailable: {message}",
                    spec.name
                ));
                Value::Null
            }
            Err(other) => return Err(other),
        };
        let mut entry = json!({
            "name": spec.name,
            "kind": spec.kind,
            "data_roles": spec.roles.iter().map(|(k, v)| (k.clone(), Value::String(v.clone()))).collect::<Map<String, Value>>(),
            "page": spec.page,
            "title": spec.title,
            "geometry": spec.geometry.to_spec_json(),
            "query": query,
            "forecast": null
        });
        if let Some(format) = &spec.format_string
            && let Some(map) = entry.as_object_mut()
        {
            map.insert("format_string".to_owned(), Value::String(format.clone()));
        }
        dataviz_render_plan::apply_display(&mut entry, &Value::Object(source.properties.clone()));
        if spec.kind == "shape" {
            entry["liveness_policy"] = json!("decorative");
            entry["shape"] = source.properties["shape"].clone();
        }
        if let Some(custom) = source.properties.get("custom_visual_spec") {
            entry["custom_spec"] = custom.clone();
        }
        if spec.kind == "image" {
            entry["liveness_policy"] = json!("decorative");
            if let Some(image) = source.properties.get("image") {
                entry["image"] = image.clone();
            }
        }
        dataviz_render_plan::analysis_plan(&mut entry);
        if let Some(target) = source.properties.get("analysis_target") {
            entry["analysis_target"] = target.clone();
        }
        resolved.push(entry);
    }
    if let Some(duplicate) = first_duplicate(specs.iter().map(|spec| spec.name.as_str())) {
        return Err(value_error(format!(
            "duplicate visual name: {}",
            tables.repr(duplicate)
        )));
    }
    let visual_count: usize = page_indices
        .iter()
        .map(|index| compiler.children_of(*index, "visual").len())
        .sum();
    let filter_total = request
        .nodes
        .iter()
        .filter(|node| node.kind == "filter" && node.tag == "filter")
        .count();
    let body = json!({
        "schema_version": "2.1.0",
        "visuals": resolved,
        "interactions": interactions.iter().map(interaction_json).collect::<Vec<_>>(),
        "description": "Power BI SourceAST-derived neutral DataVIZ render plan",
        "metadata": {
            "source": source_json,
            "model": {
                "name": model.name,
                "schema_version": model.schema_version,
                "entities": model.entities.len(),
                "metrics": model.metrics.len(),
                "parameters": model.parameters.len(),
                "relationships": model.relationships
            },
            "source_counts": {
                "pages": page_indices.len(),
                "visuals": visual_count,
                "filters": filter_total
            },
            "raw_filters_preserved": compiler.preserved,
            "diagnostics": compiler.notes,
            "limits": LIMITS
        }
    });
    Ok(Output {
        presentation,
        interaction,
        body,
        notes: compiler.notes,
    })
}
