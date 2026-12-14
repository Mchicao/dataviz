use crate::filters::{native_filter_semantics, normalize_queryref, unapplied_filter_card};
use crate::py::{
    Fail, NULL, Res, Tables, Work, as_float, ci_get, float_value, int_value, py_eq, py_str, reject,
    strip, trunc_int_text, truthy, type_name, value_error,
};
use crate::query::{Binding, Cond, Interaction, Lookup, VisualView, snapshot};
use crate::request::{Node, Request};
use serde_json::{Map, Value, json};
use std::collections::{BTreeSet, HashMap, HashSet};

pub struct Output {
    pub presentation: Value,
    pub interaction: Value,
    pub body: Value,
    pub notes: Vec<String>,
}

const PBIR_VISUAL_KIND: [(&str, &str); 41] = [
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
    ("hundredPercentStackedAreaChart", "area"),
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
    ("image", "text_box"),
    ("slicer", "slicer"),
];

const KIND_TO_INTENT: [(&str, &str); 25] = [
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
    ("target", "value"),
    ("explainby", "x_axis"),
];

const FIELD_ROLES: [&str; 12] = [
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

fn visual_kind(visual_type: &str) -> String {
    let token = strip(visual_type);
    match lookup_pair(&PBIR_VISUAL_KIND, token) {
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
        tokens.resolve(entity, name, aggregated)?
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
        "latitude" if kind == "map" => Some("row"),
        "longitude" if kind == "map" => Some("column"),
        "category" | "axis" if is_bar(kind) => Some("y_axis"),
        "y" if is_bar(kind) => Some("x_axis"),
        _ => lookup_pair(&PROJECTION_ROLE, role),
    }
}

#[test]
fn combo_line_values_and_native_kinds_keep_their_fidelity() {
    assert_eq!(projection_role("y2", "combo"), Some("comparison_metric"));
    assert_eq!(projection_role("y", "combo"), Some("y_axis"));
    assert!(FIELD_ROLES.contains(&"comparison_metric"));
    for (visual_type, kind) in [
        ("funnel", "funnel"),
        ("ribbonChart", "ribbon"),
        ("stackedAreaChart", "stacked_area"),
        ("hundredPercentStackedAreaChart", "area"),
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
}

impl Geometry {
    fn to_spec_json(&self) -> Value {
        json!({
            "x": float_value(self.x),
            "y": float_value(self.y),
            "width": float_value(self.width),
            "height": float_value(self.height),
            "z_index": int_value(&self.z_index),
            "layout_mode": "tiled"
        })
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

fn geometry(raw: Option<&Value>) -> Res<Geometry> {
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
}

#[derive(Clone)]
struct PresBinding {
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
    "stacked_area",
    "stacked_bar",
    "stacked_column",
    "table",
    "treemap",
    "waterfall",
];

fn visual_format(
    bindings: &[PresBinding],
    kind: &str,
    metric_names: &HashSet<&str>,
) -> Option<String> {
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
    bindings: Vec<PresBinding>,
    properties: Map<String, Value>,
}

#[derive(Default)]
struct VisualBindings {
    roles: Vec<(String, String)>,
    aggregates: Vec<Option<&'static str>>,
}

fn pbix_sort_keys(order: &Value, bound: &VisualBindings) -> Option<Vec<SortKey>> {
    let items = order.as_array().filter(|items| !items.is_empty())?;
    let mut keys: Vec<SortKey> = Vec::new();
    for item in items {
        let index = usize::try_from(item.as_object()?.get("index")?.as_u64()?).ok()?;
        let direction = match item["direction"].as_str()? {
            "asc" => "asc",
            "desc" => "desc",
            _ => return None,
        };
        let reference = &bound.roles.get(index)?.1;
        let aggregate = bound.aggregates.get(index).copied().flatten();
        if bound.roles.iter().enumerate().any(|(other, (_, value))| {
            value == reference && bound.aggregates.get(other).copied().flatten() != aggregate
        }) {
            return None;
        }
        if keys.iter().any(|key| key.reference == *reference) {
            return None;
        }
        keys.push(SortKey {
            reference: reference.clone(),
            direction,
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
    format_string: Option<String>,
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

    fn legacy_projections(&self, node: &Node) -> Vec<(String, String)> {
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
                    pairs.push((role.clone(), text.clone()));
                }
            }
        }
        pairs
    }

    fn pbix_bindings(&self, items: &[Value], kind: &str) -> Option<VisualBindings> {
        let mut output = VisualBindings::default();
        for item in items {
            let entity = item["entity"].as_str()?;
            let name = item["property"].as_str()?;
            let role = projection_role(&item["role"].as_str()?.to_ascii_lowercase(), kind)?;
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
                "Column" => {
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
            None => self
                .legacy_projections(node)
                .into_iter()
                .map(|(role, reference)| (role, reference, None))
                .collect(),
        };
        for (role, reference, aggregate) in pairs {
            let role_name = self.tables.lower(&role)?;
            let Some(neutral) = projection_role(&role_name, kind) else {
                self.notes.push(format!(
                    "{label}: projection role {} has no neutral mapping; skipped",
                    self.tables.repr(&role)
                ));
                continue;
            };
            let resolved = if !is_physical {
                self.resolve_projection_ref(&normalize_queryref(&reference, self.tables)?)
            } else {
                Some(reference.clone())
            };
            let Some(resolved) = resolved else {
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
                    .any(|((_, existing), op)| existing == &resolved && *op == aggregate)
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
    ) -> Res<Vec<SortKey>> {
        let Some(definition) = visual_query(raw).and_then(|query| query.get("sortDefinition"))
        else {
            if is_bar(kind) {
                self.notes.push(format!(
                    "{label}: Power BI implicit sort is unavailable; input order preserved"
                ));
            }
            return Ok(Vec::new());
        };
        if definition.is_null() {
            if is_bar(kind) {
                self.notes.push(format!(
                    "{label}: Power BI implicit sort is unavailable; input order preserved"
                ));
            }
            return Ok(Vec::new());
        }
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
            if !valid {
                self.notes.push(unsupported);
                return Ok(Vec::new());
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
                return Ok(Vec::new());
            }
            keys.push(SortKey {
                reference,
                direction: if direction == "Ascending" {
                    "asc"
                } else {
                    "desc"
                },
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
            return Ok(Vec::new());
        }
        Ok(keys)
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
        let sort_by_ref: HashMap<&str, (usize, &'static str)> = if has_query {
            sort_keys
                .iter()
                .enumerate()
                .map(|(index, key)| (key.reference.as_str(), (index, key.direction)))
                .collect()
        } else {
            HashMap::new()
        };
        let default_priority = if has_query { sort_keys.len() } else { 0 };
        let mut bindings: Vec<(usize, PresBinding)> = Vec::new();
        let mut hidden_sorts = Map::new();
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
            let (priority, sort_order) = sort_by_ref
                .get(reference.as_str())
                .map_or((default_priority, None), |(p, d)| (*p, Some(*d)));
            let binding_id = format!("{}::{role}_{index}", spec.name);
            let aggregation = aggregates.get(index).copied().flatten();
            if sort_order.is_some()
                && aggregation.is_none()
                && let Some(target) = self.sort_columns.get(reference)
            {
                hidden_sorts.insert(binding_id.clone(), Value::String(target.clone()));
            }
            bindings.push((
                priority,
                PresBinding {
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
            bindings: bindings.into_iter().map(|(_, binding)| binding).collect(),
            properties,
        })
    }

    fn lower_action(&self, action: &Value, page_ids: &HashSet<String>) -> Result<Action, String> {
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
            }),
            Some("page") if known => Ok(Action::Navigation {
                kind: "page_nav",
                target,
            }),
            Some("bookmark") if target.is_none() || known => Ok(Action::Navigation {
                kind: "bookmark",
                target,
            }),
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
    ) -> Res<(Vec<Rule>, HashSet<String>)> {
        let mut rules = Vec::new();
        let mut configured = HashSet::new();
        let Some(raw) = page.raw.as_ref().and_then(Value::as_object) else {
            return Ok((rules, configured));
        };
        let Some(items) = ci_get(raw, "visualInteractions", self.tables)?.as_array() else {
            return Ok((rules, configured));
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
            if !source_native.is_empty() {
                configured.insert(source_native.clone());
            }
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
        Ok((rules, configured))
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
        "is_visible": true,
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
            .map(|m| (format!("measure:{}", m.name), m.format_string.clone()))
            .collect(),
        sort_columns: HashMap::new(),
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
                && let Ok(token) = compiler.tokens.binding(&table.name, &column.name)
                && let Ok(target) = compiler.tokens.binding(&table.name, sort_by)
            {
                compiler
                    .sort_columns
                    .insert(format!("field:{token}"), target);
            }
            let Some(format) = &column.format else {
                continue;
            };
            if let Ok(token) = compiler.tokens.binding(&table.name, &column.name) {
                compiler
                    .metric_formats
                    .insert(format!("field:{token}"), format.clone());
            }
        }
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
        .map(|index| {
            let page = compiler.node(*index);
            if page.page_id.is_empty() {
                page.name.clone()
            } else {
                page.page_id.clone()
            }
        })
        .collect();
    for page_index in &page_indices {
        let page = compiler.node(*page_index);
        compiler.work.tick()?;
        let page_id = if page.page_id.is_empty() {
            page.name.clone()
        } else {
            page.page_id.clone()
        };
        let mut page_visual_names: Vec<String> = Vec::new();
        let mut page_visuals: Vec<PresVisual> = Vec::new();
        let mut page_nodes: Vec<(usize, String, String, usize, Vec<SortKey>)> = Vec::new();
        let mut native_to_neutral: HashMap<String, String> = HashMap::new();
        for visual_index in compiler.children_of(*page_index, "visual") {
            let node = compiler.node(visual_index);
            compiler.work.tick()?;
            let pbir_type = node.visual_type.clone();
            let native_id = node.visual_id.clone();
            let visual_name = format!("{page_id}::{native_id}");
            native_to_neutral.insert(native_id.clone(), visual_name.clone());
            let kind = visual_kind(&pbir_type);
            if !pbir_type.is_empty() && lookup_pair(&PBIR_VISUAL_KIND, &pbir_type).is_none() {
                compiler.notes.push(format!(
                    "{visual_name}: PBIR visualType {} has no direct neutral kind; preserved as an unsupported intent",
                    tables.repr(&pbir_type)
                ));
            }
            let raw = node.raw.as_ref();
            let pbix = raw
                .and_then(|r| r.get("pbix_bindings"))
                .and_then(Value::as_array);
            let mut bound = if let Some(items) = pbix {
                let bound = compiler.pbix_bindings(items, &kind).unwrap_or_default();
                if bound.roles.is_empty() {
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
            let sort_keys = if pbix.is_some() {
                let order = raw.and_then(|r| r.get("pbix_order_by"));
                match order {
                    Some(order) if !bound.roles.is_empty() => {
                        pbix_sort_keys(order, &bound).unwrap_or_else(|| {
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
                let keys = compiler.sort_keys(raw, &bound, &kind, &visual_name)?;
                let has_sort_definition = visual_query(raw)
                    .and_then(|query| query.get("sortDefinition"))
                    .is_some_and(|value| !value.is_null());
                if has_sort_definition && keys.is_empty() {
                    compiler.blocked.insert(
                        visual_name.clone(),
                        "source sort has no exact query translation",
                    );
                }
                keys
            };
            let VisualBindings { roles, aggregates } = bound;
            let has_query = !roles.is_empty();
            if has_query && model.name.is_empty() {
                return Err(value_error("from_datasource es obligatorio"));
            }
            let mut spec = Spec {
                name: visual_name.clone(),
                kind: kind.clone(),
                page: page_id.clone(),
                title: node.name.clone(),
                roles,
                geometry: geometry(raw)?,
                format_string: None,
            };
            let mut presentation = compiler.presentation_visual(
                &spec,
                &pbir_type,
                &sort_keys,
                has_query,
                &aggregates,
            )?;
            let analysis = AI_VISUAL_TYPES.contains(&pbir_type.as_str());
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
            let mut first = HashMap::new();
            for ((_, reference), op) in spec.roles.iter_mut().zip(aggregates) {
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
        let (explicit, configured) =
            compiler.cross_filter_rules(page, &page_id, &native_to_neutral)?;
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
        for (_, native_id, visual_name, spec_index, _) in &page_nodes {
            let slicer = &specs[*spec_index];
            if slicer.kind != "slicer" || configured.contains(native_id) {
                continue;
            }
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
                .filter(|name| *name != visual_name)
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
        let mut navigations: Vec<Value> = Vec::new();
        let mut drills: Vec<Value> = Vec::new();
        for (visual_index, _, visual_name, _, _) in &page_nodes {
            let Some(action) = compiler
                .node(*visual_index)
                .raw
                .as_ref()
                .and_then(|raw| raw.get("pbix_action"))
                .filter(|action| action.is_object())
            else {
                continue;
            };
            match compiler.lower_action(action, &page_ids) {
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
                Ok(Action::Navigation { kind, target }) => {
                    let action_id = format!("{visual_name}::action");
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
                        "parameters": {}
                    }));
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
                .filter(|rule| rule.source == *visual_name && rule.behavior == "filter")
                .flat_map(|rule| rule.targets.iter().cloned())
                .collect();
            for filter_index in filter_nodes {
                subtree_filters.insert(filter_index);
                let filter_node = compiler.node(filter_index);
                let lowered = if specs[*spec_index].kind == "slicer" {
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
                    Some(lowered) => conditions.extend(lowered),
                    None => {
                        let reason = "visual filter has no exact query translation";
                        compiler.blocked.insert(visual_name.clone(), reason);
                        for target in &filter_targets {
                            compiler.blocked.insert(target.clone(), reason);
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
    for spec in &specs {
        let Some(source) = last_by_id.get(spec.name.as_str()).copied() else {
            return reject("missing_presentation_visual");
        };
        let bindings: Vec<Binding> = source
            .bindings
            .iter()
            .map(|binding| Binding {
                field_name: binding.field_name.clone(),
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
            visual_id: &source.visual_id,
            unavailable: compiler.blocked.contains_key(&source.visual_id),
            bindings: &bindings,
            reduction: source.properties.get("data_reduction"),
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
        dataviz_render_plan::analysis_plan(&mut entry);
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
