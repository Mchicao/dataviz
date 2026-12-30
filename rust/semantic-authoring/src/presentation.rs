use crate::authoring::OpKind;
use crate::ir::{
    any_or_null, enum_or, flag_or, id_of, identifier, keyed_object, nested_or, number_or, numeric,
    object, parsed_items, record, safe_properties, string_items, text_or,
};
use crate::value::{Budget, EngineError, Keyed, Object, check_keys, py_repr, py_str, string};
use serde_json::Value;
use std::collections::{HashMap, HashSet};

pub const PRESENTATION_SCHEMA_VERSION: &str = "1.0.0";

pub const VISUAL_INTENTS: &[&str] = &[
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
    "scatter",
    "pie",
    "donut",
    "treemap",
    "heatmap",
    "funnel",
    "histogram",
    "box_plot",
    "bullet",
    "pareto",
    "lollipop",
    "combo",
    "ribbon",
    "packed_bubbles",
    "gantt",
    "map",
    "kpi_card",
    "table",
    "pivot_matrix",
    "waterfall",
    "gauge",
    "slicer_filter",
    "container",
    "text_box",
    "image",
    "custom_visual",
];
pub use dataviz_custom_visual::FIELD_ROLES;
const CONTAINER_KINDS: &[&str] = &["floating", "tiled", "fixed", "responsive"];
const DEFAULT_PALETTE: &[&str] = &["#2563EB", "#10B981", "#F59E0B", "#EF4444", "#8B5CF6"];

pub const GEOMETRY_KEYS: &[&str] = &[
    "x",
    "y",
    "width",
    "height",
    "z_index",
    "layout_mode",
    "padding",
];
pub const ACCESSIBILITY_KEYS: &[&str] = &[
    "alt_text",
    "aria_label",
    "tab_index",
    "screen_reader_summary",
    "high_contrast_aware",
];
pub const THEME_KEYS: &[&str] = &[
    "font_family",
    "font_size_pt",
    "primary_color",
    "background_color",
    "card_background_color",
    "text_color",
    "color_palette",
    "border_color",
    "border_width_px",
    "border_radius_px",
    "shadow_enabled",
];
pub const BINDING_KEYS: &[&str] = &[
    "binding_id",
    "field_name",
    "role",
    "aggregation",
    "format_string",
    "display_name",
    "sort_order",
];
pub const VISUAL_KEYS: &[&str] = &[
    "visual_id",
    "intent",
    "title",
    "subtitle",
    "geometry",
    "bindings",
    "style",
    "accessibility",
    "is_visible",
    "properties",
];
pub const PAGE_KEYS: &[&str] = &[
    "page_id",
    "name",
    "display_name",
    "is_hidden",
    "width",
    "height",
    "theme",
    "accessibility",
    "visuals",
    "properties",
];
pub const DOCUMENT_KEYS: &[&str] = &[
    "schema_version",
    "doc_id",
    "title",
    "theme",
    "pages",
    "metadata",
];
const OPERATION_KEYS: &[&str] = &["kind", "target", "name", "page_id", "payload"];

fn float(value: f64) -> Value {
    Value::from(value)
}

fn bounded(value: Value, key: &str, positive: bool, label: &str) -> Result<Value, String> {
    let number = numeric(&value);
    let valid = if positive {
        number > 0.0
    } else {
        number >= 0.0
    };
    if valid {
        Ok(value)
    } else if positive {
        Err(format!("{label} {key} must be positive"))
    } else {
        Err(format!("{label} {key} must be non-negative"))
    }
}

fn parse_geometry(object: Option<&Object>) -> Result<Value, String> {
    let empty = Object::new();
    let object = object.unwrap_or(&empty);
    check_keys(object, GEOMETRY_KEYS, "geometry")?;
    let label = "geometry";
    let padding = match object.get("padding") {
        None => Value::Array(vec![float(0.0); 4]),
        Some(Value::Array(items)) if items.iter().all(Value::is_number) => {
            Value::Array(items.clone())
        }
        Some(_) => return Err("geometry padding must be a list of numbers".to_owned()),
    };
    Ok(record(vec![
        ("x", number_or(object, "x", float(0.0), label)?),
        ("y", number_or(object, "y", float(0.0), label)?),
        (
            "width",
            bounded(
                number_or(object, "width", float(400.0), label)?,
                "width",
                false,
                label,
            )?,
        ),
        (
            "height",
            bounded(
                number_or(object, "height", float(300.0), label)?,
                "height",
                false,
                label,
            )?,
        ),
        (
            "z_index",
            bounded(
                number_or(object, "z_index", Value::from(0), label)?,
                "z_index",
                false,
                label,
            )?,
        ),
        (
            "layout_mode",
            enum_or(object, "layout_mode", CONTAINER_KINDS, Some("tiled"), label)?,
        ),
        ("padding", padding),
    ]))
}

fn parse_accessibility(object: Option<&Object>) -> Result<Value, String> {
    let empty = Object::new();
    let object = object.unwrap_or(&empty);
    let label = "accessibility";
    check_keys(object, ACCESSIBILITY_KEYS, label)?;
    Ok(record(vec![
        ("alt_text", text_or(object, "alt_text", "", label)?),
        ("aria_label", text_or(object, "aria_label", "", label)?),
        (
            "tab_index",
            number_or(object, "tab_index", Value::from(0), label)?,
        ),
        (
            "screen_reader_summary",
            text_or(object, "screen_reader_summary", "", label)?,
        ),
        (
            "high_contrast_aware",
            flag_or(object, "high_contrast_aware", true, label)?,
        ),
    ]))
}

fn parse_theme(object: Option<&Object>) -> Result<Value, String> {
    let empty = Object::new();
    let object = object.unwrap_or(&empty);
    let label = "theme";
    check_keys(object, THEME_KEYS, label)?;
    let palette = match object.get("color_palette") {
        None => Value::Array(DEFAULT_PALETTE.iter().map(|color| string(*color)).collect()),
        Some(_) => string_items(object, "color_palette", label)?,
    };
    Ok(record(vec![
        (
            "font_family",
            text_or(object, "font_family", "Segoe UI, sans-serif", label)?,
        ),
        (
            "font_size_pt",
            number_or(object, "font_size_pt", float(10.0), label)?,
        ),
        (
            "primary_color",
            text_or(object, "primary_color", "#111827", label)?,
        ),
        (
            "background_color",
            text_or(object, "background_color", "#FFFFFF", label)?,
        ),
        (
            "card_background_color",
            text_or(object, "card_background_color", "#FFFFFF", label)?,
        ),
        (
            "text_color",
            text_or(object, "text_color", "#1F2937", label)?,
        ),
        ("color_palette", palette),
        (
            "border_color",
            text_or(object, "border_color", "#E5E7EB", label)?,
        ),
        (
            "border_width_px",
            number_or(object, "border_width_px", float(0.0), label)?,
        ),
        (
            "border_radius_px",
            number_or(object, "border_radius_px", float(0.0), label)?,
        ),
        (
            "shadow_enabled",
            flag_or(object, "shadow_enabled", false, label)?,
        ),
    ]))
}

fn parse_binding(raw: &Value) -> Result<Value, String> {
    let label = "data binding";
    let object = keyed_object(raw, BINDING_KEYS, label)?;
    Ok(record(vec![
        ("binding_id", identifier(object, "binding_id", label)?),
        ("field_name", identifier(object, "field_name", label)?),
        ("role", enum_or(object, "role", FIELD_ROLES, None, label)?),
        ("aggregation", any_or_null(object, "aggregation")),
        ("format_string", any_or_null(object, "format_string")),
        ("display_name", any_or_null(object, "display_name")),
        ("sort_order", any_or_null(object, "sort_order")),
    ]))
}

pub fn parse_visual(raw: &Value) -> Result<Value, String> {
    let label = "visual";
    let object = keyed_object(raw, VISUAL_KEYS, label)?;
    Ok(record(vec![
        ("visual_id", identifier(object, "visual_id", label)?),
        (
            "intent",
            enum_or(object, "intent", VISUAL_INTENTS, None, label)?,
        ),
        ("title", text_or(object, "title", "", label)?),
        ("subtitle", text_or(object, "subtitle", "", label)?),
        (
            "geometry",
            nested_or(object, "geometry", label, parse_geometry)?,
        ),
        (
            "bindings",
            parsed_items(object, "bindings", label, parse_binding)?,
        ),
        ("style", nested_or(object, "style", label, parse_theme)?),
        (
            "accessibility",
            nested_or(object, "accessibility", label, parse_accessibility)?,
        ),
        ("is_visible", flag_or(object, "is_visible", true, label)?),
        (
            "properties",
            safe_properties(object, "properties", "visual")?,
        ),
    ]))
}

pub fn parse_page(raw: &Value) -> Result<Value, String> {
    let label = "page";
    let object = keyed_object(raw, PAGE_KEYS, label)?;
    Ok(record(vec![
        ("page_id", identifier(object, "page_id", label)?),
        ("name", identifier(object, "name", label)?),
        ("display_name", text_or(object, "display_name", "", label)?),
        ("is_hidden", flag_or(object, "is_hidden", false, label)?),
        (
            "width",
            bounded(
                number_or(object, "width", float(1280.0), label)?,
                "width",
                true,
                label,
            )?,
        ),
        (
            "height",
            bounded(
                number_or(object, "height", float(720.0), label)?,
                "height",
                true,
                label,
            )?,
        ),
        ("theme", nested_or(object, "theme", label, parse_theme)?),
        (
            "accessibility",
            nested_or(object, "accessibility", label, parse_accessibility)?,
        ),
        (
            "visuals",
            parsed_items(object, "visuals", label, parse_visual)?,
        ),
        ("properties", safe_properties(object, "properties", "page")?),
    ]))
}

pub fn parse_presentation(raw: &Value) -> Result<Value, String> {
    let label = "presentation IR";
    let object = keyed_object(raw, DOCUMENT_KEYS, label)?;
    let received = object.get("schema_version").unwrap_or(&Value::Null);
    if received.as_str() != Some(PRESENTATION_SCHEMA_VERSION) {
        return Err(format!(
            "Incompatible schema_version: expected {}, got {}",
            py_str(PRESENTATION_SCHEMA_VERSION),
            py_repr(received)
        ));
    }
    Ok(record(vec![
        ("schema_version", string(PRESENTATION_SCHEMA_VERSION)),
        ("doc_id", text_or(object, "doc_id", "", label)?),
        ("title", text_or(object, "title", "", label)?),
        ("theme", nested_or(object, "theme", label, parse_theme)?),
        ("pages", parsed_items(object, "pages", label, parse_page)?),
        (
            "metadata",
            safe_properties(object, "metadata", "presentation metadata")?,
        ),
    ]))
}

pub fn validate_presentation(document: &Value) -> Result<(), String> {
    let mut page_ids = HashSet::new();
    for page in document["pages"].as_array().into_iter().flatten() {
        let page_id = id_of(page, "page_id");
        if !page_ids.insert(page_id) {
            return Err(format!("Duplicate page_id detected: {}", py_str(page_id)));
        }
        let mut visual_ids = HashSet::new();
        for visual in page["visuals"].as_array().into_iter().flatten() {
            let visual_id = id_of(visual, "visual_id");
            if !visual_ids.insert(visual_id) {
                return Err(format!(
                    "Duplicate visual_id {} in page {}",
                    py_str(visual_id),
                    py_str(page_id)
                ));
            }
        }
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq)]
pub enum PresentationTarget {
    Page,
    Visual { page_id: String },
}

#[derive(Debug, Clone, PartialEq)]
pub struct PresentationOperation {
    pub kind: OpKind,
    pub target: PresentationTarget,
    pub name: String,
    pub payload: Option<Value>,
}

pub fn parse_kind(kind: &str, label: &str) -> Result<OpKind, String> {
    match kind {
        "add" => Ok(OpKind::Add),
        "update" => Ok(OpKind::Update),
        "remove" => Ok(OpKind::Remove),
        other => Err(format!("{label} op kind not allowed: {}", py_str(other))),
    }
}

impl PresentationOperation {
    pub fn parse(raw: &Value) -> Result<Self, String> {
        let object = object(raw, "presentation operation")?;
        check_keys(object, OPERATION_KEYS, "presentation operation")?;
        let (Some(Value::String(kind)), Some(Value::String(target)), Some(Value::String(name))) =
            (object.get("kind"), object.get("target"), object.get("name"))
        else {
            return Err("presentation operation kind, target and name must be strings".to_owned());
        };
        let page_id = match object.get("page_id") {
            None | Some(Value::Null) => None,
            Some(Value::String(page_id)) => Some(page_id.clone()),
            Some(_) => {
                return Err("presentation operation page_id must be a string or null".to_owned());
            }
        };
        let kind = parse_kind(kind, "presentation")?;
        if name.is_empty() {
            return Err("presentation op name must be a non-empty string".to_owned());
        }
        let target = match (target.as_str(), page_id) {
            ("page", None) => PresentationTarget::Page,
            ("page", Some(_)) => {
                return Err("page presentation ops must not carry page_id".to_owned());
            }
            ("visual", Some(page_id)) if !page_id.is_empty() => {
                PresentationTarget::Visual { page_id }
            }
            ("visual", _) => return Err("visual presentation ops require page_id".to_owned()),
            (other, _) => {
                return Err(format!(
                    "presentation op target not allowed: {}",
                    py_str(other)
                ));
            }
        };
        let raw_payload = object.get("payload").unwrap_or(&Value::Null);
        let payload = match kind {
            OpKind::Remove if raw_payload.is_null() => None,
            OpKind::Remove => {
                return Err("remove presentation ops must not carry payload".to_owned());
            }
            _ => {
                let (parsed, key) = match target {
                    PresentationTarget::Page => (parse_page(raw_payload)?, "page_id"),
                    PresentationTarget::Visual { .. } => (parse_visual(raw_payload)?, "visual_id"),
                };
                if id_of(&parsed, key) != name {
                    return Err(format!(
                        "payload id {} must equal presentation op name {}",
                        py_str(id_of(&parsed, key)),
                        py_str(name)
                    ));
                }
                Some(parsed)
            }
        };
        Ok(Self {
            kind,
            target,
            name: name.clone(),
            payload,
        })
    }
}

fn rejected(code: &'static str, message: String) -> EngineError {
    EngineError::rejected(code, message)
}

pub fn apply_identity(
    section: &mut Keyed,
    kind: OpKind,
    name: &str,
    payload: Option<&Value>,
    describe: &dyn Fn(&str) -> String,
) -> Result<(), EngineError> {
    let exists = section.get(name).is_some();
    match kind {
        OpKind::Add if exists => Err(rejected(
            "duplicate_identity",
            format!("cannot add {}: already exists", describe(name)),
        )),
        OpKind::Update | OpKind::Remove if !exists => Err(rejected(
            "missing_identity",
            format!("cannot {} {}: not found", kind.label(), describe(name)),
        )),
        OpKind::Remove => {
            section.remove(name);
            Ok(())
        }
        OpKind::Add | OpKind::Update => {
            section.set(name, payload.cloned().unwrap_or(Value::Null));
            Ok(())
        }
    }
}

pub fn materialize_presentation(
    document: &Value,
    operations: &[PresentationOperation],
    budget: &Budget,
) -> Result<Value, EngineError> {
    apply_presentation(document, &mut operations.to_vec(), budget, None)
}

pub(crate) fn apply_presentation(
    document: &Value,
    operations: &mut [PresentationOperation],
    budget: &Budget,
    metrics: Option<&HashSet<&str>>,
) -> Result<Value, EngineError> {
    if operations.len() > budget.max_operations {
        return Err(EngineError::bounds(
            "operations",
            "request exceeds the operation budget",
        ));
    }
    validate_presentation(document)
        .map_err(|message| rejected("presentation_invariant", message))?;
    let base_pages = document["pages"].as_array().map_or(&[][..], Vec::as_slice);
    let mut pages = Keyed::new(base_pages, "page_id");
    for operation in operations {
        match &operation.target {
            PresentationTarget::Page => {
                let payload = &mut operation.payload;
                if operation.kind == OpKind::Update
                    && let (Some(previous), Some(replacement)) =
                        (pages.get(&operation.name), payload.as_mut())
                {
                    let old_visuals = previous["visuals"]
                        .as_array()
                        .map_or(&[][..], Vec::as_slice);
                    let old_visuals: HashMap<_, _> = old_visuals
                        .iter()
                        .map(|visual| (id_of(visual, "visual_id"), visual))
                        .collect();
                    if let Some(visuals) = replacement["visuals"].as_array_mut() {
                        for visual in visuals {
                            if let Some(previous) = old_visuals.get(id_of(visual, "visual_id")) {
                                update_visual(previous, visual, metrics);
                            }
                        }
                    }
                }
                apply_identity(
                    &mut pages,
                    operation.kind,
                    &operation.name,
                    payload.as_ref(),
                    &|name| format!("page {}", py_str(name)),
                )?;
            }
            PresentationTarget::Visual { page_id } => {
                let Some(page) = pages.get(page_id) else {
                    return Err(rejected(
                        "missing_identity",
                        format!(
                            "cannot {} visual: page {} not found",
                            operation.kind.label(),
                            py_str(page_id)
                        ),
                    ));
                };
                let mut page = page.clone();
                let base_visuals = page["visuals"].as_array().map_or(&[][..], Vec::as_slice);
                let mut visuals = Keyed::new(base_visuals, "visual_id");
                let payload = &mut operation.payload;
                if operation.kind == OpKind::Update
                    && let (Some(previous), Some(replacement)) =
                        (visuals.get(&operation.name), payload.as_mut())
                {
                    update_visual(previous, replacement, metrics);
                }
                apply_identity(
                    &mut visuals,
                    operation.kind,
                    &operation.name,
                    payload.as_ref(),
                    &|name| format!("visual {} on page {}", py_str(name), py_str(page_id)),
                )?;
                page["visuals"] = Value::Array(visuals.into_items());
                pages.set(page_id, page);
            }
        }
    }
    let mut result = document.clone();
    result["pages"] = Value::Array(pages.into_items());
    validate_presentation(&result)
        .map_err(|message| rejected("presentation_invariant", message))?;
    Ok(result)
}

fn repairs_field(previous: &Value, replacement: &Value) -> bool {
    if !matches!(
        previous["properties"]["query_unavailable_reason"].as_str(),
        Some(
            "the data source no longer has a field that this visual uses"
                | "a field this visual uses has the same name in more than one data source"
        )
    ) {
        return false;
    }
    let fields: HashSet<_> = previous["bindings"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|item| id_of(item, "field_name"))
        .collect();
    replacement["bindings"]
        .as_array()
        .into_iter()
        .flatten()
        .any(|item| !fields.contains(id_of(item, "field_name")))
}

fn update_visual(previous: &Value, replacement: &mut Value, metrics: Option<&HashSet<&str>>) {
    let key = "query_unavailable_reason";
    if let Some(reason) = previous["properties"].get(key)
        && !repairs_field(previous, replacement)
        && let Some(properties) = replacement["properties"].as_object_mut()
    {
        properties.insert(key.to_owned(), reason.clone());
    }
    let Some(metrics) = metrics else { return };
    if previous["intent"] != replacement["intent"] || previous["intent"] == "custom_visual" {
        return;
    }
    let (Some(old), Some(new)) = (
        previous["bindings"].as_array(),
        replacement["bindings"].as_array_mut(),
    ) else {
        return;
    };
    if old.len() != new.len()
        || old
            .iter()
            .zip(&*new)
            .any(|(a, b)| a["binding_id"] != b["binding_id"] || a["role"] != b["role"])
    {
        return;
    }
    let mut changes = old.iter().zip(&*new).enumerate().filter(|(_, (a, b))| {
        a["field_name"] != b["field_name"]
            && match id_of(a, "role") {
                "value" => true,
                "x_axis" | "y_axis" => {
                    !a["aggregation"].is_null() || metrics.contains(id_of(a, "field_name"))
                }
                _ => false,
            }
    });
    let Some((main, (source, target))) = changes.next() else {
        return;
    };
    if changes.next().is_some()
        || id_of(target, "field_name").len() > 1024
        || !(target["aggregation"].is_null() || target["aggregation"].is_string())
        || id_of(target, "aggregation").len() > 64
    {
        return;
    }
    let (from, to) = (id_of(source, "field_name"), target["field_name"].clone());
    let aggregation = target["aggregation"].clone();
    for (index, (before, binding)) in old.iter().zip(new).enumerate() {
        let repeated = matches!(
            id_of(before, "role"),
            "label" | "color" | "size" | "tooltip"
        ) && binding["field_name"] == from
            && binding["aggregation"] == source["aggregation"];
        if before["field_name"] != from
            || before["aggregation"] != source["aggregation"]
            || !(index == main || repeated)
        {
            continue;
        }
        binding["field_name"] = to.clone();
        binding["aggregation"] = aggregation.clone();
        if binding["display_name"] == before["display_name"] {
            binding["display_name"] = to.clone();
        }
        if binding["format_string"] == before["format_string"] {
            binding["format_string"] = Value::Null;
        }
    }
    let hidden = format!("measure:{from}");
    if let Some(columns) = replacement["properties"]
        .get_mut("sort_by_columns")
        .and_then(Value::as_object_mut)
    {
        for (id, field) in columns {
            if *field == hidden && previous["properties"]["sort_by_columns"][id] == hidden {
                *field = string(format!("measure:{}", to.as_str().unwrap_or_default()));
            }
        }
    }
}
