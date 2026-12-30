use crate::axis_start::{EXACT_LABELS, LOST_FORMAT, LOST_MONTHS, LOST_START};
use crate::bookmarks::navigator_objects;
use crate::colors::{COLOR_MEASURE, SHADE_MEASURE};
use crate::conversions::power_bi_format;
use crate::formatting::is_wildcard;
use crate::model::{
    ExportError, PagePresentation, ParsedNumber, VisualPresentation, canonical_int_str,
    decode_nonfinite_marker, format_f64_python, parse_json_number, py_repr_str, sha256_hex,
};
use crate::page_details::button_objects;
use crate::panels::{EVERY_CATEGORY, source_role};
use crate::small_rows::{LOST_ORDER, LOST_VALUES, SMALL_ROWS};
use dataviz_powerbi_compiler::pbir_format::{
    self, PAGE_BACKGROUND, PAGE_OUTSPACE, SLICER_MODE_DROPDOWN, VC_BACKGROUND, VC_BORDER,
    VC_DROP_SHADOW, VC_GENERAL, VC_PADDING, VC_SUBTITLE, VC_TITLE, VC_VISUAL_LINK,
};
use dataviz_powerbi_compiler::readable_title;
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, BTreeSet};

pub const SCHEMA_VERSION: &str = "https://developer.microsoft.com/json-schemas/fabric/item/report/definition/versionMetadata/1.0.0/schema.json";
pub const SCHEMA_REPORT: &str = "https://developer.microsoft.com/json-schemas/fabric/item/report/definition/report/3.1.0/schema.json";
pub const SCHEMA_PAGES: &str = "https://developer.microsoft.com/json-schemas/fabric/item/report/definition/pagesMetadata/1.0.0/schema.json";
pub const SCHEMA_PAGE: &str = "https://developer.microsoft.com/json-schemas/fabric/item/report/definition/page/2.0.0/schema.json";
pub const SCHEMA_VISUAL: &str = "https://developer.microsoft.com/json-schemas/fabric/item/report/definition/visualContainer/2.5.0/schema.json";
pub const CUSTOM_THEME_NAME: &str = "dataviz_theme.json";

const MAX_REFERENCE_LINES: usize = 16;
const MISSING_FIELDS: &str = "This visual was not exported because the model has none of its fields. Add it again in Power BI.";
const UNKNOWN_TYPE: &str = "This visual was not exported because its type cannot be converted to Power BI. Add it again in Power BI.";
const MISSING_IMAGE: &str =
    "This image was not exported because its file is not available. Add it again in Power BI.";
const EMPTY_CONTAINER: &str =
    "This container has no exported visuals. Recreate its layout in Power BI.";
const MISSING_LOCATION: &str =
    "This map was not exported because it has no location field. Add it again in Power BI.";
const MISSING_VALUES: &str = "This visual was not exported because it has no value field Power BI can plot. Add it again in Power BI.";
const IMAGE_PACKAGE: &str = "RegisteredResources";
const DEFAULT_TEXT_PX: f64 = 14.0;
const DEFAULT_PADDING_PX: f64 = 5.0;
const LINE_HEIGHT: f64 = 1.35;
const LOST_COLOR: &str =
    "a measure colors this visual in the source; exported without its color scale";
const SERIES_COLOR: &str = "a measure colors this line or area in the source; Power BI gives each series one color, so it is exported without its color scale";
const MIDDLE_COLOR: &str = "the middle color sits halfway between the lowest and the highest value; the source puts it at zero when the values cross zero";
pub(crate) const DEFAULT_SCALE: &str = "without a chosen color scale the source goes from orange through gray to blue when there are negative values; this one could not be written and goes from light to dark blue";
pub(crate) const CELL_TEXT: &str = "the source writes white text on dark cells and dark text on light ones; Power BI keeps one text color";
const LOWEST_COLOR: &str = "#b9ddf1";
const HIGHEST_COLOR: &str = "#26588f";
const FLOATING_Z_BASE: i64 = 10_000;
const DEFAULT_PALETTE: [&str; 5] = ["#2563EB", "#10B981", "#F59E0B", "#EF4444", "#8B5CF6"];

#[derive(Debug, Clone, Default)]
pub struct ResolvedBinding {
    pub role: String,
    pub kind: String,
    pub table: String,
    pub name: String,
    pub display_name: String,
    pub aggregation: Option<String>,
    pub sort_order: Option<String>,
    pub format_string: Option<String>,
    pub is_numeric: bool,
    pub is_flag: bool,
    pub position: usize,
}

pub(crate) fn role_family(role: &str) -> &str {
    if let Some((base, suffix)) = role.rsplit_once('_')
        && !base.is_empty()
        && !suffix.is_empty()
        && suffix.bytes().all(|b| b.is_ascii_digit())
    {
        return base;
    }
    role
}

fn is_valid_binding(binding: &ResolvedBinding) -> bool {
    matches!(binding.kind.as_str(), "column" | "measure" | "aggregation")
}

fn is_measure_like(binding: &ResolvedBinding) -> bool {
    matches!(binding.kind.as_str(), "measure" | "aggregation")
}

fn is_column_binding(binding: &ResolvedBinding) -> bool {
    binding.kind == "column"
}

fn has_valid_bindings(bindings: &[ResolvedBinding]) -> bool {
    bindings.iter().any(is_valid_binding)
}

fn has_role(bindings: &[ResolvedBinding], wanted: &str) -> bool {
    bindings
        .iter()
        .any(|b| is_valid_binding(b) && role_family(&b.role) == wanted)
}

fn has_column_role(bindings: &[ResolvedBinding], wanted: &str) -> bool {
    bindings
        .iter()
        .any(|b| is_column_binding(b) && role_family(&b.role) == wanted)
}

fn has_measure_role(bindings: &[ResolvedBinding], wanted: &str) -> bool {
    bindings
        .iter()
        .any(|b| is_measure_like(b) && role_family(&b.role) == wanted)
}

fn can_be_scatter(bindings: &[ResolvedBinding]) -> bool {
    has_measure_role(bindings, "x_axis") && has_measure_role(bindings, "y_axis")
}

fn is_kpi_visual(bindings: &[ResolvedBinding]) -> bool {
    has_role(bindings, "target_metric")
        || (has_role(bindings, "x_axis")
            && (has_role(bindings, "value") || has_role(bindings, "y_axis")))
}

pub(crate) fn custom_layers(visual: &VisualPresentation) -> &[Value] {
    visual.properties["custom_visual_spec"]["layers"]
        .as_array()
        .map_or(&[], Vec::as_slice)
}

pub(crate) fn shown_title(visual: &VisualPresentation) -> &str {
    let native = visual.properties["pbir_visual_type"].as_str().unwrap_or("");
    let is_type_name =
        !native.is_empty() && (visual.title == native || visual.title == readable_title(native));
    if is_type_name { "" } else { &visual.title }
}

pub(crate) fn has_hidden_title(visual: &VisualPresentation) -> bool {
    display_style(visual)["show_title"].as_bool() == Some(false)
        || (shown_title(visual).is_empty() && !visual.title.is_empty())
}

pub(crate) fn is_button(visual: &VisualPresentation) -> bool {
    visual.intent == "custom_visual"
        && visual.bindings.is_empty()
        && visual.properties["pbir_visual_type"] == "actionButton"
}

fn is_page_navigator(visual: &VisualPresentation) -> bool {
    visual.intent == "custom_visual"
        && visual.bindings.is_empty()
        && visual.properties["pbir_visual_type"] == "pageNavigator"
}

pub(crate) fn is_unreadable(visual: &VisualPresentation) -> bool {
    visual.properties["query_unavailable_reason"]
        .as_str()
        .is_some_and(|reason| !reason.is_empty())
}

pub(crate) fn has_nothing_to_show(visual: &VisualPresentation) -> bool {
    visual.intent == "custom_visual"
        && visual.bindings.is_empty()
        && custom_layers(visual).is_empty()
        && shown_title(visual).is_empty()
        && !is_button(visual)
        && !is_page_navigator(visual)
        && !is_unreadable(visual)
}

fn is_decomposition_tree(visual: &VisualPresentation, bindings: &[ResolvedBinding]) -> bool {
    let native = "decompositionTreeVisual";
    if visual.properties["pbir_visual_type"] != native {
        return false;
    }
    let roles = query_state(bindings, native, &visual.intent, &mut Vec::new());
    roles.contains_key("Analyze") && roles.contains_key("ExplainBy")
}

fn custom_visual_mapping(
    visual: &VisualPresentation,
    resolved_bindings: &[ResolvedBinding],
) -> Option<(&'static str, bool)> {
    if is_decomposition_tree(visual, resolved_bindings) {
        return Some(("decompositionTreeVisual", true));
    }
    let layers = custom_layers(visual);
    if layers.is_empty() {
        return has_valid_bindings(resolved_bindings).then_some(("tableEx", false));
    }
    let marks: Vec<&str> = layers
        .iter()
        .filter_map(|layer| layer["mark"].as_str())
        .collect();
    if marks.is_empty() {
        return has_valid_bindings(resolved_bindings).then_some(("tableEx", false));
    }
    if marks.contains(&"arc") {
        let has_hole = layers.iter().any(|layer| {
            layer["inner_radius"]
                .as_f64()
                .is_some_and(|radius| radius > 0.0)
        });
        return Some((if has_hole { "donutChart" } else { "pieChart" }, false));
    }
    let has_bar = marks.contains(&"bar");
    let has_line_like = marks
        .iter()
        .any(|mark| matches!(*mark, "line" | "area" | "point" | "rule"));
    if has_bar && has_line_like {
        if has_column_role(resolved_bindings, "series")
            || has_column_role(resolved_bindings, "color")
        {
            return Some(("lineStackedColumnComboChart", false));
        }
        return Some(("lineClusteredColumnComboChart", false));
    }
    if has_bar {
        return Some(("clusteredColumnChart", false));
    }
    if marks.iter().all(|mark| *mark == "point") && can_be_scatter(resolved_bindings) {
        return Some(("scatterChart", false));
    }
    let has_secondary = has_role(resolved_bindings, "comparison_metric")
        || has_role(resolved_bindings, "target_metric")
        || layers.iter().any(|layer| layer["axis"] == "right");
    if marks.iter().all(|mark| *mark == "area") && !has_secondary {
        return Some(("areaChart", false));
    }
    if has_line_like && has_valid_bindings(resolved_bindings) {
        return Some(("lineChart", false));
    }
    has_valid_bindings(resolved_bindings).then_some(("tableEx", false))
}

fn native_slicer(visual: &VisualPresentation) -> Option<&'static str> {
    let native = visual.properties["pbir_visual_type"].as_str()?;
    ["textSlicer", "listSlicer", "advancedSlicerVisual"]
        .into_iter()
        .find(|known| *known == native)
}

pub(crate) fn visual_type_mapping(
    visual: &VisualPresentation,
    resolved_bindings: &[ResolvedBinding],
) -> Option<(&'static str, bool)> {
    match visual.intent.as_str() {
        "bar" => Some(("clusteredBarChart", true)),
        "stacked_bar" => Some(("barChart", true)),
        "percent_stacked_bar" => Some(("hundredPercentStackedBarChart", true)),
        "column" => Some(("clusteredColumnChart", true)),
        "stacked_column" => Some(("columnChart", true)),
        "percent_stacked_column" => Some(("hundredPercentStackedColumnChart", true)),
        "line" => Some(("lineChart", true)),
        "area" => Some(("areaChart", true)),
        "stacked_area" => Some(("stackedAreaChart", true)),
        "percent_stacked_area" => Some(("hundredPercentStackedAreaChart", true)),
        "ribbon" => Some(("ribbonChart", true)),
        "pie" => Some(("pieChart", true)),
        "donut" => Some(("donutChart", true)),
        "treemap" => Some(("treemap", true)),
        "funnel" => Some(("funnel", true)),
        "waterfall" => Some(("waterfallChart", true)),
        "combo" => {
            if has_column_role(resolved_bindings, "series")
                || has_column_role(resolved_bindings, "color")
            {
                Some(("lineStackedColumnComboChart", true))
            } else {
                Some(("lineClusteredColumnComboChart", true))
            }
        }
        "scatter" => Some(("scatterChart", true)),
        "map" => Some(("azureMap", true)),
        "gauge" => Some(("gauge", true)),
        "kpi" => Some(("kpi", true)),
        "card" => Some(("card", true)),
        "kpi_card" => {
            if is_kpi_visual(resolved_bindings) {
                Some(("kpi", true))
            } else {
                Some(("card", true))
            }
        }
        "multi_row_card" => Some(("multiRowCard", true)),
        "table" => Some(("tableEx", true)),
        "pivot_matrix" | "matrix" => Some(("pivotTable", true)),
        "slicer_filter" | "slicer" => Some((native_slicer(visual).unwrap_or("slicer"), true)),
        "text_box" => {
            if has_valid_bindings(resolved_bindings) && !inline_measures(visual, resolved_bindings)
            {
                Some(("tableEx", false))
            } else {
                Some(("textbox", true))
            }
        }
        "image" => Some(("image", true)),
        "shape" => Some(("shape", true)),
        "decomposition_tree" => Some(("decompositionTreeVisual", true)),
        "key_influencers" => Some(("keyDriversVisual", true)),
        "qna" => Some(("qnaVisual", true)),
        "pareto" => Some(("lineClusteredColumnComboChart", false)),
        "histogram" => Some(("clusteredColumnChart", false)),
        "lollipop" => Some(("clusteredBarChart", false)),
        "packed_bubbles" | "circle_view" => {
            if can_be_scatter(resolved_bindings) {
                Some(("scatterChart", false))
            } else {
                Some(("tableEx", false))
            }
        }
        "heatmap" | "radar" | "sankey" | "word_cloud" | "sunburst" | "polygon" | "density"
        | "box_plot" | "bullet" | "gantt" => Some(("tableEx", false)),
        "custom_visual" => custom_visual_mapping(visual, resolved_bindings),
        _ if has_valid_bindings(resolved_bindings) => Some(("tableEx", false)),
        _ => None,
    }
}

pub(crate) fn hex_id(parts: &[&str], length: usize) -> String {
    let joined = parts.join("\x1f");
    let digest = sha256_hex(joined.as_bytes());
    digest[..length].to_string()
}

pub fn page_id(page_name: &str) -> String {
    hex_id(&["page", page_name], 20)
}

pub fn visual_id(page_name: &str, visual_id_value: &str) -> String {
    hex_id(&["visual", page_name, visual_id_value], 20)
}

pub fn render_version_json() -> Value {
    json!({
        "$schema": SCHEMA_VERSION,
        "version": "2.0.0",
    })
}

pub fn image_resource(visual: &VisualPresentation) -> Option<String> {
    if visual.intent != "image" {
        return None;
    }
    picture_resource(&visual.properties["image"])
}

pub(crate) fn picture_resource(image: &Value) -> Option<String> {
    let digest = image["sha256"].as_str()?;
    let extension = match image["content_type"].as_str()? {
        "image/png" => "png",
        "image/jpeg" => "jpg",
        "image/gif" => "gif",
        "image/webp" => "webp",
        "image/svg+xml" => "svg",
        _ => return None,
    };
    let is_digest = digest.len() == 64
        && digest
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'));
    is_digest.then(|| format!("{digest}.{extension}"))
}

pub fn render_custom_theme_json(theme: &Value) -> Option<Value> {
    let obj = theme.as_object()?;
    let mut doc = Map::new();
    if let Some(items) = obj.get("color_palette").and_then(Value::as_array) {
        let colors: Vec<String> = items
            .iter()
            .take(64)
            .filter_map(|item| item.as_str().and_then(pbir_format::clean_hex))
            .collect();
        let is_default = colors.len() == DEFAULT_PALETTE.len()
            && colors
                .iter()
                .zip(DEFAULT_PALETTE.iter())
                .all(|(a, b)| a == b);
        if !colors.is_empty() && !is_default {
            doc.insert("dataColors".to_owned(), json!(colors));
        }
    }
    if let Some(bg) = obj
        .get("background_color")
        .and_then(Value::as_str)
        .and_then(pbir_format::clean_hex)
        .filter(|hex| hex != "#FFFFFF")
    {
        doc.insert("background".to_owned(), Value::String(bg));
    }
    if let Some(fg) = obj
        .get("text_color")
        .and_then(Value::as_str)
        .and_then(pbir_format::clean_hex)
        .filter(|hex| hex != "#1F2937")
    {
        doc.insert("foreground".to_owned(), Value::String(fg));
    }
    if doc.is_empty() {
        return None;
    }
    doc.insert("name".to_owned(), Value::String("DataVIZ".to_owned()));
    Some(Value::Object(doc))
}

pub fn render_report_json(filters_annotation: &[Value], images: &BTreeSet<String>) -> Value {
    render_report_json_with_theme(filters_annotation, images, false)
}

pub fn render_report_json_with_theme(
    filters_annotation: &[Value],
    images: &BTreeSet<String>,
    has_custom_theme: bool,
) -> Value {
    let versions = json!({
        "visual": "1.8.97",
        "report": "2.0.97",
        "page": "1.3.97",
    });
    let mut themes = Map::new();
    themes.insert(
        "baseTheme".to_string(),
        json!({
            "name": "CY24SU10",
            "reportVersionAtImport": &versions,
            "type": "SharedResources",
        }),
    );
    if has_custom_theme {
        themes.insert(
            "customTheme".to_string(),
            json!({
                "name": CUSTOM_THEME_NAME,
                "reportVersionAtImport": &versions,
                "type": IMAGE_PACKAGE,
            }),
        );
    }
    let mut doc = Map::new();
    doc.insert(
        "$schema".to_string(),
        Value::String(SCHEMA_REPORT.to_string()),
    );
    doc.insert("themeCollection".to_string(), Value::Object(themes));
    doc.insert(
        "settings".to_string(),
        json!({
            "useStylableVisualContainerHeader": true,
            "useEnhancedTooltips": true,
            "useDefaultAggregateDisplayName": true,
        }),
    );
    if !filters_annotation.is_empty() {
        doc.insert(
            "filterConfig".to_string(),
            json!({ "filters": filters_annotation }),
        );
    }
    let mut items: Vec<Value> = images
        .iter()
        .map(|name| json!({"name": name, "path": name, "type": "Image"}))
        .collect();
    if has_custom_theme {
        items.push(json!({
            "name": CUSTOM_THEME_NAME,
            "path": CUSTOM_THEME_NAME,
            "type": "CustomTheme",
        }));
    }
    if !items.is_empty() {
        doc.insert(
            "resourcePackages".to_string(),
            json!([{"name": IMAGE_PACKAGE, "type": IMAGE_PACKAGE, "items": items}]),
        );
    }
    Value::Object(doc)
}

pub fn render_pages_json(pages: &[PagePresentation]) -> Value {
    let page_ids: Vec<String> = pages.iter().map(|page| page_id(&page.name)).collect();
    let shown = pages.iter().position(|page| !page.is_hidden).unwrap_or(0);
    let active = page_ids.get(shown).cloned().unwrap_or_default();
    json!({
        "$schema": SCHEMA_PAGES,
        "pageOrder": page_ids,
        "activePageName": active,
    })
}

fn finite_i64(val: f64, label: &str) -> Result<i64, ExportError> {
    const LIMIT: f64 = 9_223_372_036_854_775_808.0;
    if !val.is_finite() || !(-LIMIT..LIMIT).contains(&val) {
        return Err(ExportError::value_error(format!(
            "{label} must be a finite number"
        )));
    }
    Ok(val as i64)
}

fn page_dimensions(page: &PagePresentation) -> Result<(i64, i64), ExportError> {
    let mut width = finite_i64(page.width, "page.width")?;
    let mut height = finite_i64(page.height, "page.height")?;
    for visual in &page.visuals {
        if !visual.is_visible {
            continue;
        }
        let geom = &visual.geometry;
        if geom.x.is_finite()
            && geom.y.is_finite()
            && geom.width.is_finite()
            && geom.height.is_finite()
            && geom.x >= 0.0
            && geom.y >= 0.0
            && geom.width > 0.0
            && geom.height > 0.0
        {
            let right = finite_i64((geom.x + geom.width).round_ties_even(), "page.width")?;
            let bottom = finite_i64((geom.y + geom.height).round_ties_even(), "page.height")?;
            width = width.max(right);
            height = height.max(bottom);
        }
    }
    Ok((width, height))
}

fn page_objects(page: &PagePresentation) -> Option<Value> {
    let mut objects = Map::new();
    let explicit_bg = page.properties["background_color"].as_str();
    let theme_bg = page.theme["background_color"]
        .as_str()
        .filter(|raw| pbir_format::clean_hex(raw).as_deref() != Some("#FFFFFF"));
    if let Some(bg) = explicit_bg
        .or(theme_bg)
        .and_then(|color| pbir_format::background_object(color, false))
    {
        objects.insert(PAGE_BACKGROUND.to_owned(), bg);
    }
    if let Some(outspace) = page.properties["outspace_color"]
        .as_str()
        .and_then(|color| pbir_format::background_object(color, false))
    {
        objects.insert(PAGE_OUTSPACE.to_owned(), outspace);
    }
    (!objects.is_empty()).then_some(Value::Object(objects))
}

pub fn render_page_json(
    page: &PagePresentation,
    pid: &str,
    bridge_filters: &[Value],
    visual_interactions: &[BTreeMap<String, String>],
) -> Result<Value, ExportError> {
    let display_name = if page.display_name.is_empty() {
        page.name.as_str()
    } else {
        page.display_name.as_str()
    };
    let (width, height) = page_dimensions(page)?;
    let mut doc = Map::new();
    doc.insert(
        "$schema".to_string(),
        Value::String(SCHEMA_PAGE.to_string()),
    );
    doc.insert("name".to_string(), Value::String(pid.to_string()));
    doc.insert(
        "displayName".to_string(),
        Value::String(display_name.to_string()),
    );
    doc.insert("width".to_string(), json!(width));
    doc.insert("height".to_string(), json!(height));
    doc.insert(
        "displayOption".to_string(),
        Value::String("FitToPage".to_string()),
    );
    if page.is_hidden {
        doc.insert("visibility".to_string(), "HiddenInViewMode".into());
    }
    if let Some(objects) = page_objects(page) {
        doc.insert("objects".to_string(), objects);
    }
    if !bridge_filters.is_empty() {
        doc.insert(
            "filterConfig".to_string(),
            json!({ "filters": bridge_filters }),
        );
    }
    if !visual_interactions.is_empty() {
        doc.insert(
            "visualInteractions".to_string(),
            serde_json::to_value(visual_interactions).unwrap_or(Value::Array(Vec::new())),
        );
    }
    Ok(Value::Object(doc))
}

fn position(visual: &VisualPresentation) -> Result<Value, ExportError> {
    let geom = &visual.geometry;
    let z = if geom.layout_mode == "floating" && geom.z_index < FLOATING_Z_BASE {
        FLOATING_Z_BASE.saturating_add(geom.z_index)
    } else {
        geom.z_index
    };
    Ok(json!({
        "x": finite_i64(geom.x.round_ties_even(), "visual.geometry.x")?,
        "y": finite_i64(geom.y.round_ties_even(), "visual.geometry.y")?,
        "z": z,
        "width": finite_i64(geom.width.round_ties_even(), "visual.geometry.width")?,
        "height": finite_i64(geom.height.round_ties_even(), "visual.geometry.height")?,
        "tabOrder": 0,
    }))
}

pub(crate) fn aggregate_function(name: &str) -> Option<(u8, &'static str)> {
    Some(match name {
        "sum" => (0, "Sum"),
        "avg" => (1, "Avg"),
        "count_distinct" => (2, "Count"),
        "min" => (3, "Min"),
        "max" => (4, "Max"),
        "count" => (5, "CountNonNull"),
        _ => return None,
    })
}

fn projection(binding: &ResolvedBinding) -> Value {
    let source = json!({ "SourceRef": { "Entity": binding.table } });
    let aggregate = binding.aggregation.as_deref().and_then(aggregate_function);
    let (field, query_ref) = if let Some((function, aggregate_name)) =
        aggregate.filter(|_| binding.kind == "aggregation")
    {
        let field = json!({
            "Aggregation": {
                "Expression": {
                    "Column": {
                        "Expression": source,
                        "Property": binding.name,
                    }
                },
                "Function": function,
            }
        });
        let qref = format!("{aggregate_name}({}.{})", binding.table, binding.name);
        (field, qref)
    } else if binding.kind == "measure" {
        let field = json!({
            "Measure": {
                "Expression": source,
                "Property": binding.name,
            }
        });
        let qref = format!("{}.{}", binding.table, binding.name);
        (field, qref)
    } else {
        let field = json!({
            "Column": {
                "Expression": source,
                "Property": binding.name,
            }
        });
        let qref = format!("{}.{}", binding.table, binding.name);
        (field, qref)
    };
    let is_renamed = !binding.display_name.is_empty() && binding.display_name != binding.name;
    let mut item = json!({
        "field": field,
        "queryRef": query_ref,
        "nativeQueryRef": if is_renamed { &binding.display_name } else { &binding.name },
        "active": true,
    });
    if is_renamed {
        item["displayName"] = json!(binding.display_name);
    }
    if let Some(format) = &binding.format_string {
        item["format"] = json!(power_bi_format(format));
    }
    item
}

fn sort_definition(
    bindings: &[ResolvedBinding],
    visual_type: &str,
    query_state: &Map<String, Value>,
    has_rows: bool,
) -> Option<Value> {
    let has_nested_axis = query_state
        .get("Category")
        .and_then(|bucket| bucket["projections"].as_array())
        .is_some_and(|levels| levels.len() > 1);
    let limit = if has_nested_axis || has_rows || matches!(visual_type, "tableEx" | "pivotTable") {
        usize::MAX
    } else {
        1
    };
    let sort: Vec<Value> = bindings
        .iter()
        .filter(|binding| is_valid_binding(binding))
        .filter(|binding| !has_rows || is_column_binding(binding))
        .filter_map(|binding| {
            let direction = match binding.sort_order.as_deref()? {
                "desc" => "Descending",
                _ => "Ascending",
            };
            Some(json!({"field": projection(binding)["field"], "direction": direction}))
        })
        .take(limit)
        .collect();
    (!sort.is_empty()).then(|| json!({ "sort": sort }))
}

fn push_bucket(buckets: &mut Vec<(&'static str, Vec<Value>)>, bucket: &'static str, item: Value) {
    if let Some((_, items)) = buckets.iter_mut().find(|(name, _)| *name == bucket) {
        if !items.contains(&item) {
            items.push(item);
        }
    } else {
        buckets.push((bucket, vec![item]));
    }
}

fn has_bucket(buckets: &[(&'static str, Vec<Value>)], bucket: &str) -> bool {
    buckets.iter().any(|(name, _)| *name == bucket)
}

fn name_apart(buckets: &mut [(&'static str, Vec<Value>)]) {
    let mut owners: BTreeMap<String, String> = BTreeMap::new();
    for item in buckets.iter_mut().flat_map(|(_, items)| items) {
        let field = item["queryRef"].as_str().unwrap_or_default().to_owned();
        let shown = item["nativeQueryRef"]
            .as_str()
            .unwrap_or_default()
            .to_owned();
        let mut name = shown.clone();
        let mut copies = 0;
        while owners
            .get(&name.to_lowercase())
            .is_some_and(|owner| *owner != field)
        {
            copies += 1;
            name = format!("{shown}{copies}");
        }
        owners.insert(name.to_lowercase(), field);
        item["nativeQueryRef"] = json!(name);
    }
}

fn across_axis(valid: &[(&ResolvedBinding, Value)]) -> Option<&'static str> {
    let has = |axis: &str, is_column: bool| {
        valid.iter().any(|(binding, _)| {
            role_family(&binding.role) == axis && is_column_binding(binding) == is_column
        })
    };
    if !has("x_axis", true) || !has("y_axis", true) {
        None
    } else if has("x_axis", false) && !has("y_axis", false) {
        Some("x_axis")
    } else {
        Some("y_axis")
    }
}

fn query_state(
    resolved_bindings: &[ResolvedBinding],
    visual_type: &str,
    intent: &str,
    notes: &mut Vec<String>,
) -> Map<String, Value> {
    if visual_type == "textbox" {
        return Map::new();
    }
    let mut valid: Vec<(&ResolvedBinding, Value)> = resolved_bindings
        .iter()
        .filter(|b| is_valid_binding(b))
        .map(|b| (b, projection(b)))
        .collect();
    if valid.is_empty() {
        return Map::new();
    }

    let mut buckets: Vec<(&'static str, Vec<Value>)> = Vec::new();
    match visual_type {
        "tableEx" | "slicer" | "textSlicer" | "listSlicer" | "card" | "multiRowCard" => {
            valid.sort_by_key(|(binding, _)| binding.position);
            for (b, proj) in valid {
                let is_tint = visual_type == "tableEx"
                    && role_family(&b.role) == "color"
                    && is_shown_twice(b, resolved_bindings);
                if !is_tint {
                    push_bucket(&mut buckets, "Values", proj);
                }
            }
        }
        "advancedSlicerVisual" => {
            for (b, proj) in valid {
                let bucket = if is_column_binding(b) {
                    "Values"
                } else {
                    "Label"
                };
                push_bucket(&mut buckets, bucket, proj);
            }
        }
        "pivotTable" => {
            let has_row_role = valid.iter().any(|(b, _)| {
                is_column_binding(b) && matches!(role_family(&b.role), "row" | "y_axis")
            });
            for (b, proj) in valid {
                let bucket = if is_column_binding(b) {
                    match role_family(&b.role) {
                        "row" | "y_axis" => "Rows",
                        "column" | "x_axis" => "Columns",
                        "series" | "color" | "detail" => {
                            if !has_row_role && !has_bucket(&buckets, "Rows") {
                                "Rows"
                            } else {
                                "Columns"
                            }
                        }
                        _ => "Values",
                    }
                } else {
                    "Values"
                };
                push_bucket(&mut buckets, bucket, proj);
            }
        }
        "kpi" => {
            for (b, proj) in valid {
                let bucket = match role_family(&b.role) {
                    "target_metric" | "comparison_metric" => "Goal",
                    "tooltip" => "Tooltips",
                    "x_axis" | "row" | "column" => "TrendLine",
                    "value" | "y_axis" => "Indicator",
                    _ if is_column_binding(b) => "TrendLine",
                    _ => "Indicator",
                };
                push_bucket(&mut buckets, bucket, proj);
            }
        }
        "gauge" => {
            for (b, proj) in valid {
                let bucket = match role_family(&b.role) {
                    "min" => "MinValue",
                    "max" => "MaxValue",
                    "target_metric" | "comparison_metric" => "TargetValue",
                    "tooltip" => "Tooltips",
                    _ => "Y",
                };
                push_bucket(&mut buckets, bucket, proj);
            }
        }
        "treemap" => {
            let has_group_col = valid.iter().any(|(b, _)| {
                is_column_binding(b)
                    && matches!(
                        role_family(&b.role),
                        "x_axis" | "row" | "column" | "color" | "y_axis"
                    )
            });
            let has_val_measure = valid.iter().any(|(b, _)| {
                is_measure_like(b)
                    && matches!(role_family(&b.role), "value" | "size" | "y_axis" | "x_axis")
            });
            for (b, proj) in valid {
                let role = role_family(&b.role);
                let bucket = if role == "tooltip" {
                    "Tooltips"
                } else if is_column_binding(b) {
                    if matches!(role, "detail" | "series") && has_group_col {
                        "Details"
                    } else {
                        "Group"
                    }
                } else if matches!(role, "color" | "series" | "label" | "detail") && has_val_measure
                {
                    "Tooltips"
                } else {
                    "Values"
                };
                push_bucket(&mut buckets, bucket, proj);
            }
        }
        "waterfallChart" => {
            let has_val_measure = valid.iter().any(|(b, _)| {
                is_measure_like(b) && matches!(role_family(&b.role), "y_axis" | "value" | "x_axis")
            });
            for (b, proj) in valid {
                let role = role_family(&b.role);
                let bucket = if role == "tooltip" {
                    "Tooltips"
                } else if is_column_binding(b) {
                    if matches!(role, "series" | "color" | "detail") {
                        "Breakdown"
                    } else {
                        "Category"
                    }
                } else if matches!(role, "color" | "series" | "label") && has_val_measure {
                    "Tooltips"
                } else {
                    "Y"
                };
                push_bucket(&mut buckets, bucket, proj);
            }
        }
        "scatterChart" => {
            let is_detailed = valid
                .iter()
                .any(|(b, _)| is_column_binding(b) && role_family(&b.role) == "detail");
            let colors: Vec<Value> = valid
                .iter()
                .filter(|(b, _)| matches!(role_family(&b.role), "series" | "color"))
                .map(|(_, proj)| proj.clone())
                .collect();
            let has_column = |families: &[&str]| {
                valid
                    .iter()
                    .any(|(b, _)| is_column_binding(b) && families.contains(&role_family(&b.role)))
            };
            let is_paired = has_column(&["x_axis"]) && has_column(&["y_axis"]);
            let is_split = has_column(&["series", "color"]);
            for (b, proj) in valid {
                let is_repeated =
                    matches!(role_family(&b.role), "row" | "column") && colors.contains(&proj);
                if is_detailed && is_repeated {
                    continue;
                }
                let bucket = match role_family(&b.role) {
                    "x_axis" => "X",
                    "y_axis" => "Y",
                    "size" => "Size",
                    "play" => "Play",
                    "tooltip" => "Tooltips",
                    "series" | "color" => {
                        if is_column_binding(b) {
                            "Series"
                        } else {
                            "Tooltips"
                        }
                    }
                    "detail" | "label" | "row" | "column" if is_column_binding(b) => "Category",
                    "value" => {
                        if !has_bucket(&buckets, "Y") {
                            "Y"
                        } else if !has_bucket(&buckets, "X") {
                            "X"
                        } else if !has_bucket(&buckets, "Size") {
                            "Size"
                        } else {
                            "Tooltips"
                        }
                    }
                    _ => {
                        if is_column_binding(b) {
                            "Category"
                        } else {
                            "Tooltips"
                        }
                    }
                };
                if bucket != "Category" || !is_paired {
                    push_bucket(&mut buckets, bucket, proj);
                } else if !is_split && !has_bucket(&buckets, "Series") {
                    push_bucket(&mut buckets, "Series", proj);
                } else if !colors.contains(&proj) {
                    notes.push(format!("Power BI admite un solo campo de detalle cuando los ejes X e Y son columnas. Se omite el detalle de {}.", b.name));
                }
            }
        }
        "azureMap" => {
            let has_size_measure = valid.iter().any(|(b, _)| {
                is_measure_like(b)
                    && matches!(role_family(&b.role), "size" | "value" | "y_axis" | "x_axis")
            });
            let is_placed = valid.iter().any(|(b, _)| {
                is_column_binding(b)
                    && !matches!(
                        role_family(&b.role),
                        "detail" | "tooltip" | "series" | "color"
                    )
            });
            for (b, proj) in valid {
                let role = role_family(&b.role);
                if role == "detail" && is_column_binding(b) && is_placed {
                    continue;
                }
                let bucket = if role == "tooltip" {
                    "Tooltips"
                } else if matches!(role, "series" | "color") {
                    if is_column_binding(b) {
                        "Series"
                    } else if has_size_measure {
                        "Tooltips"
                    } else {
                        "Size"
                    }
                } else if is_column_binding(b) {
                    "Category"
                } else if matches!(role, "label" | "detail") && has_size_measure {
                    "Tooltips"
                } else {
                    "Size"
                };
                push_bucket(&mut buckets, bucket, proj);
            }
        }
        "pieChart" | "donutChart" => {
            let has_primary_cat = valid.iter().any(|(b, _)| {
                is_column_binding(b)
                    && matches!(
                        role_family(&b.role),
                        "x_axis" | "color" | "row" | "column" | "y_axis"
                    )
            });
            let has_val_measure = valid.iter().any(|(b, _)| {
                is_measure_like(b)
                    && matches!(role_family(&b.role), "value" | "y_axis" | "size" | "x_axis")
            });
            for (b, proj) in valid {
                let role = role_family(&b.role);
                let bucket = if role == "tooltip" {
                    "Tooltips"
                } else if is_column_binding(b) {
                    if matches!(role, "detail" | "series") && has_primary_cat {
                        "Series"
                    } else {
                        "Category"
                    }
                } else if matches!(role, "color" | "series" | "label") && has_val_measure {
                    "Tooltips"
                } else {
                    "Y"
                };
                push_bucket(&mut buckets, bucket, proj);
            }
        }
        "funnel" => {
            for (b, proj) in valid {
                let bucket = if role_family(&b.role) == "tooltip" {
                    "Tooltips"
                } else if is_column_binding(b) {
                    "Category"
                } else {
                    "Y"
                };
                push_bucket(&mut buckets, bucket, proj);
            }
        }
        "lineClusteredColumnComboChart"
        | "lineStackedColumnComboChart"
        | "lineChart"
        | "areaChart" => {
            let is_combo = matches!(
                visual_type,
                "lineClusteredColumnComboChart" | "lineStackedColumnComboChart"
            );
            let has_explicit_y2 = valid.iter().any(|(b, _)| {
                matches!(role_family(&b.role), "comparison_metric" | "target_metric")
            });
            let has_cat_axis = valid.iter().any(|(b, _)| {
                is_column_binding(b) && matches!(role_family(&b.role), "x_axis" | "y_axis")
            });
            let has_primary_y = valid.iter().any(|(b, _)| {
                is_measure_like(b) && matches!(role_family(&b.role), "y_axis" | "value" | "x_axis")
            });
            let is_split = valid.iter().any(|(b, _)| {
                is_column_binding(b) && matches!(role_family(&b.role), "series" | "color")
            });
            let across = across_axis(&valid);
            let mut pareto_y_seen = false;
            for (b, proj) in valid {
                let role = match role_family(&b.role) {
                    "detail" if is_column_binding(b) && is_split => {
                        if !resolved_bindings.iter().any(|other| {
                            is_column_binding(other)
                                && matches!(role_family(&other.role), "series" | "color")
                                && other.table == b.table
                                && other.name == b.name
                        }) {
                            notes.push(format!("Power BI admite un solo campo en Series. Se conserva el color y se agregan los valores sin el detalle de {}.", b.name));
                        }
                        continue;
                    }
                    "detail" => "series",
                    role => role,
                };
                let bucket = if role == "tooltip" {
                    "Tooltips"
                } else if is_column_binding(b)
                    && (role == "small_multiple"
                        || (role == "row" && has_cat_axis)
                        || across == Some(role))
                {
                    "Rows"
                } else if matches!(role, "series" | "color") {
                    if is_column_binding(b) {
                        "Series"
                    } else if has_primary_y {
                        "Tooltips"
                    } else {
                        "Y"
                    }
                } else if matches!(role, "comparison_metric" | "target_metric") {
                    "Y2"
                } else if is_column_binding(b) {
                    "Category"
                } else if role == "label" && has_primary_y {
                    "Tooltips"
                } else if is_combo && intent == "pareto" && !has_explicit_y2 {
                    if !pareto_y_seen {
                        pareto_y_seen = true;
                        "Y"
                    } else {
                        "Y2"
                    }
                } else {
                    "Y"
                };
                push_bucket(&mut buckets, bucket, proj);
            }
        }
        "decompositionTreeVisual" => {
            for (b, proj) in valid {
                let bucket = if role_family(&b.role) == "tooltip" {
                    "Tooltips"
                } else if is_column_binding(b) {
                    "ExplainBy"
                } else {
                    "Analyze"
                };
                push_bucket(&mut buckets, bucket, proj);
            }
        }
        "keyDriversVisual" => {
            for (b, proj) in valid {
                let bucket = if role_family(&b.role) == "tooltip" {
                    "Tooltips"
                } else if is_column_binding(b) {
                    "ExplainBy"
                } else {
                    "Target"
                };
                push_bucket(&mut buckets, bucket, proj);
            }
        }
        _ => {
            let has_cat_axis = valid.iter().any(|(b, _)| {
                is_column_binding(b) && matches!(role_family(&b.role), "x_axis" | "y_axis")
            });
            let across = if visual_type.to_lowercase().contains("bar") {
                "x_axis"
            } else {
                "y_axis"
            };
            let is_crossed = ["x_axis", "y_axis"].iter().all(|axis| {
                valid
                    .iter()
                    .any(|(b, _)| is_column_binding(b) && role_family(&b.role) == *axis)
            });
            let has_primary_y = valid.iter().any(|(b, _)| {
                is_measure_like(b)
                    && matches!(
                        role_family(&b.role),
                        "y_axis"
                            | "value"
                            | "x_axis"
                            | "comparison_metric"
                            | "target_metric"
                            | "size"
                    )
            });
            for (b, proj) in valid {
                let role = role_family(&b.role);
                let bucket = if role == "tooltip" {
                    "Tooltips"
                } else if is_column_binding(b)
                    && (role == "small_multiple"
                        || (role == "row" && has_cat_axis)
                        || (role == across && is_crossed))
                {
                    "Rows"
                } else if matches!(role, "series" | "color") {
                    if is_column_binding(b) {
                        "Series"
                    } else if has_primary_y {
                        "Tooltips"
                    } else {
                        "Y"
                    }
                } else if is_column_binding(b) {
                    "Category"
                } else if role == "label" && has_primary_y {
                    "Tooltips"
                } else {
                    "Y"
                };
                push_bucket(&mut buckets, bucket, proj);
            }
        }
    }

    let mut state = Map::new();
    name_apart(&mut buckets);
    for (name, items) in buckets {
        state.insert(name.to_string(), json!({ "projections": items }));
    }
    state
}

pub(crate) fn is_cartesian(visual_type: &str) -> bool {
    matches!(
        visual_type,
        "clusteredBarChart"
            | "barChart"
            | "hundredPercentStackedBarChart"
            | "clusteredColumnChart"
            | "columnChart"
            | "hundredPercentStackedColumnChart"
            | "lineChart"
            | "areaChart"
            | "stackedAreaChart"
            | "hundredPercentStackedAreaChart"
            | "lineClusteredColumnComboChart"
            | "lineStackedColumnComboChart"
            | "ribbonChart"
            | "waterfallChart"
            | "scatterChart"
    )
}

pub(crate) fn display_style(visual: &VisualPresentation) -> &Value {
    &visual.properties["display_style"]
}

fn style_str<'a>(visual: &'a VisualPresentation, key: &str) -> Option<&'a str> {
    display_style(visual)[key]
        .as_str()
        .or_else(|| visual.properties[key].as_str())
        .or_else(|| visual.style[key].as_str())
}

fn style_f64(visual: &VisualPresentation, key: &str) -> Option<f64> {
    display_style(visual)[key]
        .as_f64()
        .or_else(|| visual.properties[key].as_f64())
        .or_else(|| visual.style[key].as_f64())
        .filter(|n| n.is_finite())
}

fn style_bool(visual: &VisualPresentation, key: &str) -> Option<bool> {
    display_style(visual)[key]
        .as_bool()
        .or_else(|| visual.properties[key].as_bool())
        .or_else(|| visual.style[key].as_bool())
}

fn number_properties(
    spec: &Value,
    units: &str,
    decimals: &str,
) -> impl Iterator<Item = (String, Value)> {
    let scale = spec["units"]
        .as_f64()
        .and_then(pbir_format::decimal_literal);
    let digits = spec["decimals"].as_i64().map(pbir_format::integer_literal);
    [(units.to_owned(), scale), (decimals.to_owned(), digits)]
        .into_iter()
        .filter_map(|(name, value)| Some((name, value?)))
}

fn axis_properties(spec: &Value, default_hide_title: bool, can_invert: bool) -> Map<String, Value> {
    let mut props = Map::new();
    if let Some(show) = spec["show"].as_bool() {
        props.insert("show".to_owned(), pbir_format::bool_literal(show));
    }
    let show_title = spec["show_title"].as_bool().or_else(|| {
        spec["title"]
            .as_str()
            .filter(|t| !t.is_empty())
            .map(|_| true)
    });
    if let Some(shown) = show_title {
        props.insert("showAxisTitle".to_owned(), pbir_format::bool_literal(shown));
    } else if default_hide_title {
        props.insert("showAxisTitle".to_owned(), pbir_format::bool_literal(false));
    }
    if let Some(title) = spec["title"].as_str().filter(|t| !t.is_empty()) {
        props.insert("titleText".to_owned(), pbir_format::text_literal(title));
    }
    for (src, dst) in [("start", "start"), ("end", "end")] {
        if let Some(lit) = spec[src].as_f64().and_then(pbir_format::decimal_literal) {
            props.insert(dst.to_owned(), lit);
        }
    }
    props.extend(number_properties(
        spec,
        "labelDisplayUnits",
        "labelPrecision",
    ));
    if spec["discrete"] == true {
        props.insert(
            "axisType".to_owned(),
            pbir_format::text_literal("Categorical"),
        );
    }
    if can_invert && spec["reversed"] == true {
        props.insert("invertAxis".to_owned(), pbir_format::bool_literal(true));
    }
    props
}

fn inverts(visual: &VisualPresentation, side: &str, visual_type: &str) -> bool {
    is_cartesian(visual_type)
        && visual.intent != "circle_view"
        && (side, visual_type) != ("category", "waterfallChart")
}

fn draws_steps(visual_type: &str) -> bool {
    matches!(
        visual_type,
        "lineChart"
            | "areaChart"
            | "stackedAreaChart"
            | "hundredPercentStackedAreaChart"
            | "lineClusteredColumnComboChart"
            | "lineStackedColumnComboChart"
    )
}

fn has_free_start(visual_type: &str) -> bool {
    matches!(
        visual_type,
        "lineChart"
            | "areaChart"
            | "stackedAreaChart"
            | "lineClusteredColumnComboChart"
            | "lineStackedColumnComboChart"
            | "scatterChart"
    )
}

fn step_place(visual: &VisualPresentation) -> Option<&'static str> {
    match visual.properties["line_type"].as_str()? {
        "step_before" => Some("before"),
        "step_center" => Some("center"),
        "step_after" => Some("after"),
        _ => None,
    }
}

pub(crate) fn lost_looks(
    document: &Value,
    visual: &VisualPresentation,
) -> Vec<(&'static str, &'static str)> {
    let visual_type = document["visual"]["visualType"].as_str().unwrap_or("");
    let axes = &visual.properties["axes"];
    let is_reversed = |side: &str| axes[side]["reversed"].as_bool();
    let value = is_reversed("value") == Some(true);
    let second = is_reversed("second").unwrap_or(value);
    let is_apart = document["visual"]["query"]["queryState"]["Y2"].is_object()
        && display_style(visual)["second_axis"]["show"] != false;
    let has_lost_side = ["category", "value"]
        .into_iter()
        .any(|side| is_reversed(side) == Some(true) && !inverts(visual, side, visual_type));
    let mut lost = Vec::new();
    if has_lost_side || second != (value && !is_apart) {
        lost.push((
            "axis_direction",
            "Power BI cannot reverse this axis; exported in its usual direction",
        ));
    }
    if step_place(visual).is_some() && !draws_steps(visual_type) {
        lost.push((
            "line_type",
            "the exported visual cannot draw step lines; exported without them",
        ));
    }
    if visual.properties[LOST_START] == true && has_free_start(visual_type) {
        lost.push((
            "axis_start",
            "the value axis starts at zero in the source; exported with an automatic start because its values can be negative",
        ));
    }
    let ranges = &visual.properties["axis_ranges"];
    if visual.bindings.iter().any(|binding| {
        ranges[source_role(visual, binding)]["missing"]
            .as_str()
            .is_some_and(|mode| !mode.is_empty())
    }) {
        lost.push((
            "missing_values",
            "Power BI uses its own display settings for missing values",
        ));
    }
    if visual.properties[LOST_MONTHS] == true {
        lost.push((
            "month_names",
            "the source shows month names; exported as month numbers",
        ));
    }
    for (name, category, note) in [
        (
            LOST_FORMAT,
            "axis_format",
            "the axis has its own number format in the source; exported with the format of its measure",
        ),
        (
            LOST_VALUES,
            "row_values",
            "the source prints values beside each row; exported as tooltips",
        ),
        (
            LOST_ORDER,
            "row_order",
            "the source sorts its rows by a measure; exported in the order of their names",
        ),
    ] {
        if visual.properties[name] == true {
            lost.push((category, note));
        }
    }
    let has_labels = display_style(visual)["show_data_labels"] == true;
    if visual.properties["partial_labels"] == true || (has_labels && visual_type == "scatterChart")
    {
        lost.push((
            "labels",
            "the exported visual cannot show the data labels of the source; exported without them",
        ));
    }
    let query_state = document["visual"]["query"]["queryState"].as_object();
    if reference_lines_object(visual, visual_type, query_state.unwrap_or(&Map::new())).1 {
        lost.push((
            "analytics_line",
            "Power BI cannot calculate or draw one of its reference lines; exported without it",
        ));
    }
    lost
}

fn card_font_size(visual: &VisualPresentation) -> Option<f64> {
    if let Some(size) = display_style(visual)["font_size_pt"]
        .as_f64()
        .filter(|n| n.is_finite() && (6.0..=45.0).contains(n))
    {
        return Some(size);
    }
    let has_title = !visual.title.is_empty() && !has_hidden_title(visual);
    let title_h = if has_title { 26.0 } else { 0.0 };
    let avail_h = (visual.geometry.height - title_h - 10.0).max(12.0);
    let by_h = (avail_h / 1.45).floor();
    let by_w = (visual.geometry.width / 10.0).floor().max(10.0);
    let fit = by_h.min(by_w).clamp(10.0, 45.0);
    (fit < 45.0).then_some(fit)
}

fn card_objects(visual: &VisualPresentation) -> Map<String, Value> {
    let mut objects = Map::new();
    let show_cat = display_style(visual)["show_category_labels"]
        .as_bool()
        .unwrap_or(false);
    objects.insert(
        "categoryLabels".to_owned(),
        json!([{"properties": {"show": pbir_format::bool_literal(show_cat)}}]),
    );
    let mut labels = Map::new();
    if let Some(lit) = card_font_size(visual).and_then(pbir_format::decimal_literal) {
        labels.insert("fontSize".to_owned(), lit);
    }
    let style = display_style(visual);
    if let Some((hex, _)) = style["text_color"]
        .as_str()
        .and_then(pbir_format::parse_hex_color)
    {
        labels.insert("color".to_owned(), pbir_format::solid_color(&hex));
    }
    if let Some(family) = style["font_family"].as_str().filter(|s| !s.is_empty()) {
        labels.insert("fontFamily".to_owned(), pbir_format::text_literal(family));
    }
    for key in ["bold", "italic", "underline"] {
        if let Some(flag) = style[key].as_bool() {
            labels.insert(key.to_owned(), pbir_format::bool_literal(flag));
        }
    }
    if !labels.is_empty() {
        objects.insert(
            "labels".to_owned(),
            json!([{"properties": Value::Object(labels)}]),
        );
    }
    objects
}

fn default_state(properties: Map<String, Value>) -> Value {
    json!([{"properties": properties, "selector": {"id": "default"}}])
}

fn shape_objects(visual: &VisualPresentation) -> Map<String, Value> {
    let mut objects = Map::new();
    let shape = &visual.properties["shape"];
    let form = shape["form"].as_str().unwrap_or("rectangle");
    objects.insert(
        "shape".to_owned(),
        json!([{"properties": {"tileShape": pbir_format::text_literal(pbir_format::tile_shape_name(form))}}]),
    );
    if !shape.is_object() {
        return objects;
    }
    let mut fill = Map::new();
    if let Some(opacity) = shape["fill_opacity"].as_f64().filter(|n| n.is_finite()) {
        let clamped = opacity.clamp(0.0, 1.0);
        fill.insert("show".to_owned(), pbir_format::bool_literal(clamped > 0.0));
        if clamped > 0.0
            && let Some(lit) = pbir_format::decimal_literal(((1.0 - clamped) * 100.0).round())
        {
            fill.insert("transparency".to_owned(), lit);
        }
    }
    if let Some((hex, _)) = shape["fill"]
        .as_str()
        .and_then(pbir_format::parse_hex_color)
    {
        fill.entry("show".to_owned())
            .or_insert_with(|| pbir_format::bool_literal(true));
        fill.insert("fillColor".to_owned(), pbir_format::solid_color(&hex));
    }
    if !fill.is_empty() {
        objects.insert("fill".to_owned(), default_state(fill));
    }
    let mut outline = Map::new();
    if let Some(width) = shape["stroke_width"].as_f64().filter(|n| n.is_finite()) {
        let clamped = width.clamp(0.0, 1024.0);
        outline.insert("show".to_owned(), pbir_format::bool_literal(clamped > 0.0));
        if clamped > 0.0
            && let Some(lit) = pbir_format::decimal_literal(clamped)
        {
            outline.insert("weight".to_owned(), lit);
        }
    }
    if let Some((hex, _)) = shape["stroke"]
        .as_str()
        .and_then(pbir_format::parse_hex_color)
    {
        outline
            .entry("show".to_owned())
            .or_insert_with(|| pbir_format::bool_literal(true));
        outline.insert("lineColor".to_owned(), pbir_format::solid_color(&hex));
    }
    if !outline.is_empty() {
        objects.insert("outline".to_owned(), default_state(outline));
    }
    if let Some(angle) = shape["rotation"]
        .as_f64()
        .filter(|n| n.is_finite() && n.abs() > 1e-9)
    {
        objects.insert(
            "rotation".to_owned(),
            json!([{"properties": {"shapeAngle": pbir_format::integer_literal(angle.round() as i64)}}]),
        );
    }
    if let Some(caption) = shape["text"].as_str().filter(|s| !s.is_empty()) {
        let label = Map::from_iter([
            ("show".to_owned(), pbir_format::bool_literal(true)),
            ("text".to_owned(), pbir_format::text_literal(caption)),
        ]);
        objects.insert("text".to_owned(), default_state(label));
    }
    objects
}

fn slicer_objects(visual: &VisualPresentation, selections: &[&Value]) -> Map<String, Value> {
    let mut objects = Map::new();
    let style = display_style(visual);
    let is_short = visual.geometry.height.is_finite()
        && visual.geometry.height > 0.0
        && visual.geometry.height <= 80.0;

    let mut header = Map::new();
    if style["show_title"].as_bool() == Some(false) {
        header.insert("show".to_owned(), pbir_format::bool_literal(false));
    } else if !shown_title(visual).is_empty() {
        header.insert("show".to_owned(), pbir_format::bool_literal(true));
        header.insert("text".to_owned(), pbir_format::text_literal(&visual.title));
        let text_size = style["font_size_pt"]
            .as_f64()
            .filter(|n| n.is_finite() && (6.0..=45.0).contains(n))
            .or_else(|| is_short.then_some(9.0));
        if let Some(lit) = text_size.and_then(pbir_format::decimal_literal) {
            header.insert("textSize".to_owned(), lit);
        }
        if let Some((hex, _)) = style["text_color"]
            .as_str()
            .and_then(pbir_format::parse_hex_color)
        {
            header.insert("fontColor".to_owned(), pbir_format::solid_color(&hex));
        }
        if let Some(family) = style["font_family"].as_str().filter(|s| !s.is_empty()) {
            header.insert("fontFamily".to_owned(), pbir_format::text_literal(family));
        }
        for key in ["bold", "italic", "underline"] {
            if let Some(flag) = style[key].as_bool() {
                header.insert(key.to_owned(), pbir_format::bool_literal(flag));
            }
        }
    }
    if !header.is_empty() {
        objects.insert(
            "header".to_owned(),
            json!([{"properties": Value::Object(header)}]),
        );
    }

    let mode_and_orient = style["slicer_style"]
        .as_str()
        .and_then(pbir_format::slicer_mode_encoding)
        .or_else(|| is_short.then_some((SLICER_MODE_DROPDOWN, None)));
    let mut orientation = None;
    if let Some((mode_token, orient_token)) = mode_and_orient {
        objects.insert(
            "data".to_owned(),
            json!([{"properties": {"mode": pbir_format::literal_expr(mode_token)}}]),
        );
        orientation = orient_token;
    }

    let mode = if selections.iter().any(|s| s["parameter"] == true) {
        Some("single")
    } else {
        style["selection_mode"].as_str()
    };
    if let Some(sel_mode) = mode {
        let mut sel = Map::new();
        if sel_mode == "single" {
            sel.insert("singleSelect".to_owned(), pbir_format::bool_literal(true));
            if !selections.is_empty() {
                sel.insert(
                    "strictSingleSelect".to_owned(),
                    pbir_format::bool_literal(true),
                );
            }
        } else if sel_mode == "multi" {
            sel.insert("singleSelect".to_owned(), pbir_format::bool_literal(false));
        }
        if !sel.is_empty() {
            objects.insert(
                "selection".to_owned(),
                json!([{"properties": Value::Object(sel)}]),
            );
        }
    }

    let mut general_entries: Vec<Value> = selections
        .iter()
        .map(|item| json!({"properties": {"filter": {"filter": item["filter"]}}}))
        .collect();
    if let Some(orient) = orientation {
        let orient_val = pbir_format::literal_expr(orient);
        if let Some(first) = general_entries.first_mut()
            && let Some(props) = first["properties"].as_object_mut()
        {
            props.insert("orientation".to_owned(), orient_val);
        } else {
            general_entries.push(json!({"properties": {"orientation": orient_val}}));
        }
    }
    if !general_entries.is_empty() {
        objects.insert("general".to_owned(), Value::Array(general_entries));
    }
    objects
}

fn legend_object(visual: &VisualPresentation) -> Option<Value> {
    let spec = visual.properties["legend"].as_object()?;
    let mut props = Map::new();
    if let Some(show) = spec.get("show").and_then(Value::as_bool) {
        props.insert("show".to_owned(), pbir_format::bool_literal(show));
    }
    if let Some(pos) = spec
        .get("position")
        .and_then(Value::as_str)
        .and_then(pbir_format::legend_position_name)
    {
        props.insert("position".to_owned(), pbir_format::text_literal(pos));
    }
    if let Some(show_title) = spec.get("show_title").and_then(Value::as_bool) {
        props.insert(
            "showTitle".to_owned(),
            pbir_format::bool_literal(show_title),
        );
    }
    if let Some(title) = spec
        .get("title")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        props.insert("titleText".to_owned(), pbir_format::text_literal(title));
    }
    (!props.is_empty()).then(|| json!([{"properties": Value::Object(props)}]))
}

fn role_projections<'a>(query_state: &'a Map<String, Value>, role: &str) -> &'a [Value] {
    query_state
        .get(role)
        .and_then(|role| role["projections"].as_array())
        .map_or(&[], Vec::as_slice)
}

fn line_measure<'a>(
    visual: &VisualPresentation,
    visual_type: &str,
    query_state: &'a Map<String, Value>,
    line: &Value,
) -> Option<&'a Value> {
    let is_plain = visual_type != "scatterChart"
        && line["scope"] == "table"
        && line["measure"] == line["axis_measure"]
        && query_state
            .keys()
            .all(|role| matches!(role.as_str(), "Category" | "Y" | "Tooltips"))
        && visual.bindings.iter().all(|binding| {
            matches!(
                binding.role.as_str(),
                "category" | "tooltip" | "value" | "x_axis" | "y_axis"
            )
        });
    match (
        role_projections(query_state, "Category"),
        role_projections(query_state, "Y"),
    ) {
        ([_], [measure]) if is_plain => Some(&measure["queryRef"]),
        _ => None,
    }
}

fn line_name(line: &Value) -> (String, &'static str) {
    let name = match line["compute"].as_str() {
        Some("average") => "Average",
        Some("median") => "Median",
        Some("min") => "Minimum",
        Some("max") => "Maximum",
        _ => "Constant",
    };
    let label = line["label"]
        .as_str()
        .unwrap_or("")
        .replace("<Computation>", name);
    let plain = label.replace("<Value>", "");
    let plain = plain.trim_matches(|item: char| item.is_whitespace() || ":=-".contains(item));
    let shown = match (label.contains("<Value>"), plain.is_empty()) {
        (true, true) => "Value",
        (true, false) => "ValueAndName",
        _ => "Name",
    };
    let plain = if plain.is_empty() { name } else { plain };
    (plain.to_owned(), shown)
}

fn reference_line(
    visual: &VisualPresentation,
    visual_type: &str,
    query_state: &Map<String, Value>,
    line: &Value,
) -> Option<(&'static str, Value)> {
    if line["style"] == "none" {
        return None;
    }
    let mut props = Map::new();
    let mut selector = json!({});
    props.insert("show".to_owned(), pbir_format::bool_literal(true));
    let function = match line["compute"].as_str() {
        Some("average") => Some(1),
        Some("min") => Some(3),
        Some("max") => Some(4),
        Some("median") => Some(6),
        Some("constant") | None => None,
        Some(_) => return None,
    };
    let card = if let Some(function) = function {
        let measure = line_measure(visual, visual_type, query_state, line)?;
        selector["metadata"] = measure.clone();
        props.insert(
            "value".to_owned(),
            json!({"expr": {"Aggregation": {
                "Expression": {"SelectRef": {"ExpressionName": measure}},
                "Function": function,
            }}}),
        );
        "referenceLine"
    } else {
        let value = line["value"]
            .as_f64()
            .and_then(pbir_format::decimal_literal)?;
        props.insert("value".to_owned(), value);
        match line["axis"].as_str() {
            Some("x") if visual_type == "scatterChart" => "xAxisReferenceLine",
            Some("second") if query_state.contains_key("Y2") => "y2AxisReferenceLine",
            Some("x" | "second") => return None,
            _ => "y1AxisReferenceLine",
        }
    };
    let (name, shown) = line_name(line);
    if line["compute"].is_string() {
        props.insert("displayName".to_owned(), pbir_format::text_literal(&name));
        if line["show_label"] == true {
            if let Some(decimals) = line["decimals"].as_i64() {
                props.insert(
                    "dataLabelDecimalPoints".to_owned(),
                    pbir_format::integer_literal(decimals),
                );
            }
            props.insert("dataLabelText".to_owned(), pbir_format::text_literal(shown));
        }
    } else if let Some(label) = line["label"].as_str().filter(|text| !text.is_empty()) {
        props.insert("displayName".to_owned(), pbir_format::text_literal(label));
    }
    if let Some((hex, _)) = line["color"]
        .as_str()
        .and_then(pbir_format::parse_hex_color)
    {
        props.insert("lineColor".to_owned(), pbir_format::solid_color(&hex));
    }
    if let Some(style) = line["style"]
        .as_str()
        .filter(|style| matches!(*style, "solid" | "dashed" | "dotted"))
        .or(line["compute"].is_string().then_some("solid"))
    {
        props.insert("style".to_owned(), pbir_format::text_literal(style));
    }
    if let Some(is_shown) = line["show_label"].as_bool() {
        props.insert(
            "dataLabelShow".to_owned(),
            pbir_format::bool_literal(is_shown),
        );
    }
    Some((card, json!({"selector": selector, "properties": props})))
}

fn reference_lines_object(
    visual: &VisualPresentation,
    visual_type: &str,
    query_state: &Map<String, Value>,
) -> (Map<String, Value>, bool) {
    let mut cards: Map<String, Value> = Map::new();
    let mut has_lost = false;
    let lines = visual.properties["reference_lines"].as_array();
    for line in lines
        .into_iter()
        .flatten()
        .filter(|line| line["native"] != true)
    {
        let found = is_cartesian(visual_type)
            .then_some(line)
            .and_then(|line| reference_line(visual, visual_type, query_state, line));
        let Some((card, mut item)) = found else {
            has_lost = true;
            continue;
        };
        if let Value::Array(items) = cards.entry(card).or_insert_with(|| json!([])) {
            if items.len() == MAX_REFERENCE_LINES {
                has_lost = true;
                continue;
            }
            item["selector"]["id"] = json!(items.len().to_string());
            items.push(item);
        }
    }
    (cards, has_lost)
}

fn visual_objects(
    visual: &VisualPresentation,
    visual_type: &str,
    qstate: &Map<String, Value>,
    selections: &[&Value],
) -> Map<String, Value> {
    if visual_type == "card" {
        return card_objects(visual);
    }
    if visual_type == "shape" {
        return shape_objects(visual);
    }
    if native_slicer(visual) == Some(visual_type) {
        return Map::new();
    }
    if visual_type == "slicer" {
        return slicer_objects(visual, selections);
    }
    let mut objects = Map::new();
    let style = display_style(visual);
    if is_cartesian(visual_type) {
        let cat_props = axis_properties(
            &visual.properties["axes"]["category"],
            true,
            inverts(visual, "category", visual_type),
        );
        if !cat_props.is_empty() {
            objects.insert(
                "categoryAxis".to_owned(),
                json!([{"properties": Value::Object(cat_props)}]),
            );
        }
        let mut val_props = axis_properties(
            &visual.properties["axes"]["value"],
            true,
            inverts(visual, "value", visual_type),
        );
        if matches!(
            visual_type,
            "lineClusteredColumnComboChart" | "lineStackedColumnComboChart"
        ) {
            let sec = &style["second_axis"];
            if let Some(shown) = sec["show"].as_bool() {
                val_props.insert("secShow".to_owned(), pbir_format::bool_literal(shown));
            } else if visual.intent == "custom_visual" && qstate.contains_key("Y2") {
                val_props.insert("secShow".to_owned(), pbir_format::bool_literal(true));
            }
            for (src, dst) in [("start", "secStart"), ("end", "secEnd")] {
                if let Some(lit) = sec[src].as_f64().and_then(pbir_format::decimal_literal) {
                    val_props.insert(dst.to_owned(), lit);
                }
            }
            val_props.extend(number_properties(
                sec,
                "secLabelDisplayUnits",
                "secLabelPrecision",
            ));
        }
        let rows = visual.properties[SMALL_ROWS]
            .as_i64()
            .filter(|_| qstate.contains_key("Rows"));
        if let Some(rows) = rows {
            objects.insert(
                "smallMultiplesLayout".to_owned(),
                json!([{"properties": {
                    "rowCount": pbir_format::integer_literal(rows),
                    "columnCount": pbir_format::integer_literal(1),
                }}]),
            );
            if visual.properties["axes"]["value"]["independent"] == true {
                for (name, value) in [("sharedAxis", false), ("scaleToFit", true)] {
                    val_props.insert(name.to_owned(), pbir_format::bool_literal(value));
                }
            }
        }
        if !val_props.is_empty() {
            objects.insert(
                "valueAxis".to_owned(),
                json!([{"properties": Value::Object(val_props)}]),
            );
        }
        if visual_type == "lineChart" {
            let sec = &style["second_axis"];
            let mut y2_props = Map::new();
            if let Some(shown) = sec["show"].as_bool() {
                y2_props.insert("show".to_owned(), pbir_format::bool_literal(shown));
            } else if visual.intent == "custom_visual" && qstate.contains_key("Y2") {
                y2_props.insert("show".to_owned(), pbir_format::bool_literal(true));
            }
            for (src, dst) in [("start", "secStart"), ("end", "secEnd")] {
                if let Some(lit) = sec[src].as_f64().and_then(pbir_format::decimal_literal) {
                    y2_props.insert(dst.to_owned(), lit);
                }
            }
            y2_props.extend(number_properties(
                sec,
                "secLabelDisplayUnits",
                "secLabelPrecision",
            ));
            if !y2_props.is_empty() {
                objects.insert(
                    "y2Axis".to_owned(),
                    json!([{"properties": Value::Object(y2_props)}]),
                );
            }
        }
        objects.extend(reference_lines_object(visual, visual_type, qstate).0);
    }
    if visual_type == "scatterChart"
        && let Some(show_cat) = style["show_category_labels"].as_bool()
    {
        objects.insert(
            "categoryLabels".to_owned(),
            json!([{"properties": {"show": pbir_format::bool_literal(show_cat)}}]),
        );
    }
    let mut line_style = Map::new();
    if visual_type == "lineChart" && visual.intent == "custom_visual" {
        let layers = custom_layers(visual);
        if layers.iter().any(|layer| layer["mark"] == "area") {
            line_style.insert("areaShow".to_owned(), pbir_format::bool_literal(true));
        }
        if layers.iter().any(|layer| layer["mark"] == "point") {
            line_style.insert("showMarker".to_owned(), pbir_format::bool_literal(true));
        }
    }
    if let Some(place) = step_place(visual).filter(|_| draws_steps(visual_type)) {
        for (name, value) in [("lineChartType", "step"), ("interpolationStep", place)] {
            line_style.insert(name.to_owned(), pbir_format::text_literal(value));
        }
    }
    if !line_style.is_empty() {
        objects.insert(
            "lineStyles".to_owned(),
            json!([{"properties": Value::Object(line_style)}]),
        );
    }
    if let Some(legend) = legend_object(visual) {
        objects.insert("legend".to_owned(), legend);
    }
    objects
}

fn shows_labels(visual_type: &str) -> bool {
    matches!(
        visual_type,
        "clusteredBarChart"
            | "barChart"
            | "hundredPercentStackedBarChart"
            | "clusteredColumnChart"
            | "columnChart"
            | "lineChart"
            | "areaChart"
            | "lineClusteredColumnComboChart"
            | "lineStackedColumnComboChart"
            | "ribbonChart"
            | "waterfallChart"
            | "treemap"
    )
}

fn labelled_values(bindings: &[ResolvedBinding]) -> (usize, usize) {
    let labels: Vec<&ResolvedBinding> = bindings
        .iter()
        .filter(|binding| is_measure_like(binding) && role_family(&binding.role) == "label")
        .collect();
    let drawn = labels
        .iter()
        .filter(|label| {
            bindings.iter().any(|binding| {
                matches!(
                    role_family(&binding.role),
                    "value" | "x_axis" | "y_axis" | "size"
                ) && projection(binding)["field"] == projection(label)["field"]
            })
        })
        .count();
    (labels.len(), drawn)
}

fn label_style(visual: &VisualPresentation, is_shown: bool) -> Value {
    let mut style = json!({"show": pbir_format::bool_literal(is_shown)});
    let is_exact = is_shown && visual.properties[EXACT_LABELS] == true;
    if let Some(units) = pbir_format::decimal_literal(1.0).filter(|_| is_exact) {
        style["labelDisplayUnits"] = units;
    }
    json!([{"properties": style}])
}

pub(crate) fn loses_labels(visual_type: &str, bindings: &[ResolvedBinding]) -> bool {
    if matches!(
        visual_type,
        "tableEx" | "pivotTable" | "card" | "multiRowCard" | "kpi" | "slicer" | "textbox"
    ) {
        return false;
    }
    let (labels, drawn) = labelled_values(bindings);
    labels > drawn || (labels > 0 && !shows_labels(visual_type))
}

fn measure_colors(bindings: &[ResolvedBinding]) -> Vec<&ResolvedBinding> {
    bindings
        .iter()
        .filter(|binding| is_measure_like(binding) && role_family(&binding.role) == "color")
        .collect()
}

fn is_shown_twice(color: &ResolvedBinding, bindings: &[ResolvedBinding]) -> bool {
    let field = &projection(color)["field"];
    bindings.iter().any(|binding| {
        is_valid_binding(binding)
            && role_family(&binding.role) != "color"
            && projection(binding)["field"] == *field
    })
}

pub(crate) fn has_scale(visual: &VisualPresentation) -> bool {
    ["min_color", "max_color"].iter().all(|key| {
        visual.properties["color_scale"][*key]
            .as_str()
            .and_then(pbir_format::clean_hex)
            .is_some()
    })
}

struct ColorRule<'a> {
    measure: &'a ResolvedBinding,
    object: &'static str,
    property: &'static str,
}

fn color_rule<'a>(
    visual: &VisualPresentation,
    visual_type: &str,
    bindings: &'a [ResolvedBinding],
    state: &Map<String, Value>,
) -> Option<ColorRule<'a>> {
    let shown = |bucket: &str| {
        state
            .get(bucket)
            .and_then(|bucket| bucket["projections"].as_array())
            .map_or(&[][..], Vec::as_slice)
    };
    let measure = match measure_colors(bindings)[..] {
        [measure] => measure,
        [] if visual_type == "pivotTable" => bindings
            .iter()
            .find(|binding| is_measure_like(binding) && role_family(&binding.role) == "value")?,
        _ => return None,
    };
    let has_members = measure.kind == "measure" && visual.properties[COLOR_MEASURE].is_string();
    if !measure.is_numeric && !has_members {
        return None;
    }
    let is_split = !shown("Series").is_empty() || !shown("Details").is_empty();
    let (object, property) = match visual_type {
        _ if is_split => return None,
        "treemap" | "scatterChart" => ("dataPoint", "fill"),
        "clusteredBarChart" | "barChart" | "clusteredColumnChart" | "columnChart"
            if shown("Y").len() == 1 =>
        {
            ("dataPoint", "fill")
        }
        "azureMap" => ("bubbleLayer", "fillColor"),
        "tableEx" => match visual.intent.as_str() {
            "table" if is_shown_twice(measure, bindings) => ("values", "backColor"),
            "table" | "text_box" | "custom_visual" => return None,
            _ => ("values", "backColor"),
        },
        "pivotTable"
            if has_scale(visual)
                && ["Rows", "Columns", "Values"]
                    .iter()
                    .all(|bucket| shown(bucket).len() == 1)
                && shown("Values")[0]["field"] == projection(measure)["field"] =>
        {
            ("values", "backColor")
        }
        _ => return None,
    };
    Some(ColorRule {
        measure,
        object,
        property,
    })
}

fn middle_color(visual: &VisualPresentation) -> Option<String> {
    if !has_scale(visual) {
        return None;
    }
    visual.properties["color_scale"]["mid_color"]
        .as_str()
        .and_then(pbir_format::clean_hex)
}

pub(crate) struct Shaded {
    pub(crate) is_measure: bool,
    pub(crate) table: String,
    pub(crate) name: String,
    pub(crate) aggregation: String,
    pub(crate) columns: Vec<(String, String)>,
}

pub(crate) fn has_middle_color(visual: &VisualPresentation) -> bool {
    middle_color(visual).is_some()
}

pub(crate) fn shaded(visual: &VisualPresentation, bindings: &[ResolvedBinding]) -> Option<Shaded> {
    let (visual_type, _) = visual_type_mapping(visual, bindings)?;
    let state = query_state(bindings, visual_type, &visual.intent, &mut Vec::new());
    let rule = color_rule(visual, visual_type, bindings, &state)?;
    let columns = state
        .iter()
        .filter(|(bucket, _)| *bucket != "Tooltips")
        .filter_map(|(_, bucket)| bucket["projections"].as_array())
        .flatten()
        .filter_map(|item| {
            let column = &item["field"]["Column"];
            let table = column["Expression"]["SourceRef"]["Entity"].as_str()?;
            Some((table.to_owned(), column["Property"].as_str()?.to_owned()))
        })
        .collect();
    Some(Shaded {
        is_measure: rule.measure.kind == "measure",
        table: rule.measure.table.clone(),
        name: rule.measure.name.clone(),
        aggregation: rule.measure.aggregation.clone().unwrap_or_default(),
        columns,
    })
}

pub(crate) fn has_shaded_cells(document: &Value) -> bool {
    document["visual"]["objects"]["values"]
        .as_array()
        .into_iter()
        .flatten()
        .any(|entry| is_wildcard(entry) && entry["properties"]["backColor"].is_object())
}

pub(crate) fn moved_middle(document: &Value) -> Option<&'static str> {
    document["visual"]["objects"]
        .as_object()
        .into_iter()
        .flat_map(Map::values)
        .filter_map(Value::as_array)
        .flatten()
        .filter_map(|entry| entry["properties"].as_object())
        .flat_map(Map::values)
        .map(|value| &value["solid"]["color"]["expr"]["FillRule"]["FillRule"]["linearGradient3"])
        .any(|gradient| gradient["mid"].is_object() && gradient["mid"].get("value").is_none())
        .then_some(MIDDLE_COLOR)
}

fn color_scale(visual: &VisualPresentation, rule: &ColorRule) -> Value {
    let measure = rule.measure;
    let mut selector = json!({"data": [{"dataViewWildcard": {"matchingOption": 1}}]});
    if rule.object == "values" {
        selector["metadata"] = projection(measure)["queryRef"].clone();
    }
    let entry = |color: Value| {
        json!([{
            "properties": {rule.property: {"solid": {"color": {"expr": color}}}},
            "selector": selector,
        }])
    };
    let written = |property: &str| {
        let name = visual.properties[property]
            .as_str()
            .filter(|_| measure.kind == "measure")?;
        Some(json!({"Measure": {
            "Expression": {"SourceRef": {"Entity": measure.table}},
            "Property": name,
        }}))
    };
    if let Some(color) = written(COLOR_MEASURE) {
        return entry(color);
    }
    let shade = written(SHADE_MEASURE);
    let custom_scale = has_scale(visual).then_some(&visual.properties["color_scale"]);
    let limit = |key: &str, default: &str| {
        custom_scale
            .and_then(|scale| scale[key].as_str())
            .and_then(pbir_format::clean_hex)
            .unwrap_or_else(|| default.to_owned())
    };
    let low = limit("min_color", LOWEST_COLOR);
    let high = limit("max_color", HIGHEST_COLOR);
    let color = |value: &str, share: &str| {
        let mut stop = json!({"color": {"Literal": {"Value": format!("'{value}'")}}});
        if shade.is_some() {
            stop["value"] = json!({"Literal": {"Value": share}});
        }
        stop
    };
    let strategy = json!({"strategy": {"Literal": {"Value": "'noColor'"}}});
    let gradient = match middle_color(visual) {
        Some(middle) => json!({"linearGradient3": {
            "min": color(&low, "0D"),
            "mid": color(&middle, "0.5D"),
            "max": color(&high, "1D"),
            "nullColoringStrategy": strategy,
        }}),
        None => json!({"linearGradient2": {
            "min": color(&low, "0D"),
            "max": color(&high, "1D"),
            "nullColoringStrategy": strategy,
        }}),
    };
    entry(json!({"FillRule": {
        "Input": shade.clone().unwrap_or_else(|| projection(measure)["field"].clone()),
        "FillRule": gradient,
    }}))
}

pub(crate) fn hide_totals(document: &mut Value) {
    let (card, names): (_, &[&str]) = match document["visual"]["visualType"].as_str() {
        Some("tableEx") => ("total", &["totals"]),
        Some("pivotTable") => ("subTotals", &["rowSubtotals", "columnSubtotals"]),
        _ => return,
    };
    let hidden: Map<String, Value> = names
        .iter()
        .map(|name| ((*name).to_owned(), pbir_format::bool_literal(false)))
        .collect();
    document["visual"]["objects"][card] = json!([{"properties": hidden}]);
}

fn level_totals(shown: &Value, levels: &[Value]) -> (bool, Vec<Value>) {
    let Some(shown) = shown.as_array() else {
        return (true, Vec::new());
    };
    let is_shown: Vec<bool> = (0..levels.len())
        .map(|level| shown.iter().any(|known| *known == json!(level)))
        .collect();
    if !is_shown.contains(&false) || !is_shown.contains(&true) {
        return (levels.is_empty() || is_shown.contains(&true), Vec::new());
    }
    let entries = levels.iter().zip(is_shown).map(|(level, is_shown)| {
        json!({
            "properties": {"levelSubtotalEnabled": pbir_format::bool_literal(is_shown)},
            "selector": {"metadata": level["queryRef"]},
        })
    });
    (true, entries.collect())
}

pub(crate) fn write_totals(document: &mut Value, visual: &VisualPresentation) {
    let totals = &display_style(visual)["totals"];
    if !totals.is_object() {
        return;
    }
    if document["visual"]["visualType"] != "pivotTable" {
        if totals["rows"].as_array().is_some_and(Vec::is_empty) {
            hide_totals(document);
        }
        return;
    }
    let state = document["visual"]["query"]["queryState"]
        .as_object()
        .cloned()
        .unwrap_or_default();
    let mut shown = Map::new();
    let mut entries = Vec::new();
    let position = match totals["row_position"].as_str() {
        Some("top") => Some("Top"),
        Some("bottom") => Some("Bottom"),
        _ => None,
    };
    if let Some(position) = position {
        shown.insert(
            "rowSubtotalsPosition".into(),
            pbir_format::text_literal(position),
        );
    }
    for (axis, bucket, every, by_level) in [
        ("rows", "Rows", "rowSubtotals", "perRowLevel"),
        ("columns", "Columns", "columnSubtotals", "perColumnLevel"),
    ] {
        let (is_shown, levels) = level_totals(&totals[axis], role_projections(&state, bucket));
        if !is_shown {
            shown.insert(every.to_owned(), pbir_format::bool_literal(false));
        }
        if !levels.is_empty() {
            shown.insert(by_level.to_owned(), pbir_format::bool_literal(true));
        }
        entries.extend(levels);
    }
    if !shown.is_empty() {
        entries.insert(0, json!({"properties": shown}));
        document["visual"]["objects"]["subTotals"] = entries.into();
    }
}

fn member_literal(member: &str, is_numeric: bool, is_flag: bool) -> Option<Value> {
    if is_flag {
        return matches!(member, "true" | "false").then(|| json!({"Literal": {"Value": member}}));
    }
    if !is_numeric {
        return Some(pbir_format::text_literal(member)["expr"].clone());
    }
    if let Ok(number) = member.parse::<i64>() {
        return Some(json!({"Literal": {"Value": format!("{number}L")}}));
    }
    let number = member.parse::<f64>().ok()?;
    number
        .is_finite()
        .then(|| json!({"Literal": {"Value": format!("{member}D")}}))
}

fn member_colors(
    visual: &VisualPresentation,
    bindings: &[ResolvedBinding],
    state: &Map<String, Value>,
) -> Option<Value> {
    if !measure_colors(bindings).is_empty() && !state.contains_key("Series") {
        return None;
    }
    let (map, target_bucket) = if let Some(m) = visual.properties["series_colors"].as_object() {
        (m, "Series")
    } else {
        let m = visual.properties["category_colors"].as_object()?;
        (m, "Category")
    };
    let field = state
        .get(target_bucket)
        .or_else(|| state.get("Category"))
        .and_then(|bucket| bucket["projections"].as_array())
        .and_then(|items| items.first())
        .map(|item| &item["field"])?;
    let shown = bindings
        .iter()
        .filter(|binding| projection(binding)["field"] == *field);
    let is_numeric = shown.clone().any(|binding| binding.is_numeric);
    let is_flag = shown.clone().any(|binding| binding.is_flag);
    let mut entries = Vec::new();
    for (member, raw_color) in map {
        let Some((hex, _)) = raw_color.as_str().and_then(pbir_format::parse_hex_color) else {
            continue;
        };
        let Some(literal) = member_literal(member, is_numeric, is_flag) else {
            continue;
        };
        entries.push(json!({
            "properties": {"fill": pbir_format::solid_color(&hex)},
            "selector": {"data": [{"scopeId": {"Comparison": {
                "ComparisonKind": 0,
                "Left": field,
                "Right": literal,
            }}}]},
        }));
    }
    (!entries.is_empty()).then_some(Value::Array(entries))
}

fn layer_colors(visual: &VisualPresentation, bindings: &[ResolvedBinding]) -> Option<Value> {
    let mut entries: Vec<Value> = Vec::new();
    for layer in custom_layers(visual) {
        let Some((hex, _)) = layer["color"]
            .as_str()
            .and_then(pbir_format::parse_hex_color)
        else {
            continue;
        };
        let Some(binding) = ["y_role", "x_role"].into_iter().find_map(|key| {
            let role = layer[key].as_str()?;
            bindings
                .iter()
                .find(|binding| binding.role == role && is_measure_like(binding))
        }) else {
            continue;
        };
        let selector = json!({"metadata": projection(binding)["queryRef"]});
        if entries.iter().all(|entry| entry["selector"] != selector) {
            entries.push(json!({
                "properties": {"fill": pbir_format::solid_color(&hex)},
                "selector": selector,
            }));
        }
    }
    (entries.len() > 1).then_some(Value::Array(entries))
}

fn single_mark_color(visual: &VisualPresentation) -> Option<Value> {
    let raw = display_style(visual)["color"].as_str().or_else(|| {
        custom_layers(visual)
            .first()
            .and_then(|layer| layer["color"].as_str())
    })?;
    let (hex, _) = pbir_format::parse_hex_color(raw)?;
    Some(json!([{"properties": {"fill": pbir_format::solid_color(&hex)}}]))
}

pub(crate) fn lost_measure_color(
    document: &Value,
    bindings: &[ResolvedBinding],
) -> Option<&'static str> {
    let visual = &document["visual"];
    let visual_type = visual["visualType"].as_str().unwrap_or_default();
    let is_colored = visual["objects"]
        .as_object()
        .into_iter()
        .flat_map(Map::values)
        .filter_map(Value::as_array)
        .flatten()
        .any(is_wildcard);
    if visual_type == "textbox" || is_colored || measure_colors(bindings).is_empty() {
        return None;
    }
    Some(match visual_type {
        "lineChart"
        | "areaChart"
        | "stackedAreaChart"
        | "hundredPercentStackedAreaChart"
        | "ribbonChart" => SERIES_COLOR,
        _ => LOST_COLOR,
    })
}

pub(crate) fn image_objects(name: &str, fit: &str) -> Map<String, Value> {
    let scaling = match fit {
        "contain" => "Fit",
        "none" => "Normal",
        _ => "Fill",
    };
    let mut objects = Map::new();
    objects.insert(
        "general".to_owned(),
        json!([{"properties": {"imageUrl": {"expr": {"ResourcePackageItem": {
            "PackageName": IMAGE_PACKAGE,
            "PackageType": 1,
            "ItemName": name,
        }}}}}]),
    );
    objects.insert(
        "imageScaling".to_owned(),
        json!([{"properties": {"imageScalingType": pbir_format::text_literal(scaling)}}]),
    );
    objects
}

pub(crate) fn font_properties(style: &Value) -> Map<String, Value> {
    let mut props = Map::new();
    if let Some((hex, _)) = style["text_color"]
        .as_str()
        .and_then(pbir_format::parse_hex_color)
    {
        props.insert("fontColor".to_owned(), pbir_format::solid_color(&hex));
    }
    if let Some(lit) = style["font_size_pt"]
        .as_f64()
        .filter(|n| (6.0..=45.0).contains(n))
        .and_then(pbir_format::decimal_literal)
    {
        props.insert("fontSize".to_owned(), lit);
    }
    if let Some(family) = style["font_family"].as_str().filter(|s| !s.is_empty()) {
        props.insert("fontFamily".to_owned(), pbir_format::text_literal(family));
    }
    for key in ["bold", "italic", "underline"] {
        if let Some(flag) = style[key].as_bool() {
            props.insert(key.to_owned(), pbir_format::bool_literal(flag));
        }
    }
    props
}

fn title_objects(visual: &VisualPresentation) -> Map<String, Value> {
    let mut objects = Map::new();
    let style = display_style(visual);
    if has_hidden_title(visual) {
        objects.insert(
            VC_TITLE.to_owned(),
            json!([{"properties": {"show": pbir_format::bool_literal(false)}}]),
        );
        return objects;
    }
    if !visual.title.is_empty() {
        let mut props = font_properties(style);
        props.insert("text".to_owned(), pbir_format::text_literal(&visual.title));
        props.insert("show".to_owned(), pbir_format::bool_literal(true));
        props.insert("titleWrap".to_owned(), pbir_format::bool_literal(true));
        if let Some((hex, _)) = style["title_background_color"]
            .as_str()
            .and_then(pbir_format::parse_hex_color)
        {
            props.insert("background".to_owned(), pbir_format::solid_color(&hex));
        }
        if let Some(align) = style["text_align"]
            .as_str()
            .and_then(pbir_format::text_alignment_name)
        {
            props.insert("alignment".to_owned(), pbir_format::text_literal(align));
        }
        objects.insert(
            VC_TITLE.to_owned(),
            json!([{"properties": Value::Object(props)}]),
        );
        let sub_props = if visual.subtitle.is_empty() {
            json!({"show": pbir_format::bool_literal(false)})
        } else {
            json!({
                "show": pbir_format::bool_literal(true),
                "text": pbir_format::text_literal(&visual.subtitle),
            })
        };
        objects.insert(VC_SUBTITLE.to_owned(), json!([{"properties": sub_props}]));
    } else if !visual.subtitle.is_empty() {
        objects.insert(
            VC_SUBTITLE.to_owned(),
            json!([{"properties": {
                "show": pbir_format::bool_literal(true),
                "text": pbir_format::text_literal(&visual.subtitle),
            }}]),
        );
    }
    objects
}

pub(crate) fn visual_background_color(visual: &VisualPresentation) -> Option<&str> {
    if let Some(raw) = display_style(visual)["background_color"].as_str() {
        return Some(raw);
    }
    if let Some(raw) = visual.properties["background_color"].as_str() {
        return Some(raw);
    }
    visual.style["background_color"]
        .as_str()
        .filter(|raw| pbir_format::clean_hex(raw).as_deref() != Some("#FFFFFF"))
}

fn container_objects(
    visual: &VisualPresentation,
    visual_type: &str,
    is_image: bool,
) -> Map<String, Value> {
    let skip_title = matches!(visual_type, "textbox" | "slicer" | "actionButton");
    let mut objects = if skip_title {
        Map::new()
    } else {
        title_objects(visual)
    };
    if let Some(bg) = visual_background_color(visual)
        .and_then(|color| pbir_format::background_object(color, true))
    {
        objects.insert(VC_BACKGROUND.to_owned(), bg);
    }
    let border_w = style_f64(visual, "border_width_px").unwrap_or(0.0);
    let border_r = style_f64(visual, "border_radius_px").unwrap_or(0.0);
    if let Some(border) =
        pbir_format::border_object(style_str(visual, "border_color"), border_w, border_r)
    {
        objects.insert(VC_BORDER.to_owned(), border);
    }
    if style_bool(visual, "shadow_enabled") == Some(true) {
        objects.insert(
            VC_DROP_SHADOW.to_owned(),
            json!([{"properties": {"show": pbir_format::bool_literal(true)}}]),
        );
    }
    if visual.geometry.padding.len() == 4
        && visual
            .geometry
            .padding
            .iter()
            .any(|v| v.is_finite() && *v > 0.0)
    {
        let mut pad = Map::new();
        for (key, val) in [
            ("top", visual.geometry.padding[0]),
            ("right", visual.geometry.padding[1]),
            ("bottom", visual.geometry.padding[2]),
            ("left", visual.geometry.padding[3]),
        ] {
            if let Some(lit) = pbir_format::decimal_literal(val.max(0.0)) {
                pad.insert(key.to_owned(), lit);
            }
        }
        if !pad.is_empty() {
            objects.insert(
                VC_PADDING.to_owned(),
                json!([{"properties": Value::Object(pad)}]),
            );
        }
    }
    let mut general = Map::new();
    let image_alt = visual.properties["image"]["alt"]
        .as_str()
        .filter(|alt| is_image && !alt.is_empty());
    let described = visual.accessibility["alt_text"]
        .as_str()
        .filter(|alt| !alt.is_empty());
    if let Some(alt) = image_alt.or(described) {
        general.insert("altText".to_owned(), pbir_format::text_literal(alt));
    }
    if is_image && let Some(href) = visual.properties["image"]["href"].as_str() {
        objects.insert(
            VC_VISUAL_LINK.to_owned(),
            json!([{"properties": {
                "show": pbir_format::bool_literal(true),
                "type": pbir_format::text_literal("WebUrl"),
                "webUrl": pbir_format::text_literal(href),
            }}]),
        );
    }
    if visual.geometry.layout_mode == "floating" {
        general.insert("keepLayerOrder".to_owned(), pbir_format::bool_literal(true));
    }
    if !general.is_empty() {
        objects.insert(
            VC_GENERAL.to_owned(),
            json!([{"properties": Value::Object(general)}]),
        );
    }
    objects
}

fn text_run_style(source: &Value, default_font: bool) -> Map<String, Value> {
    let mut style = Map::new();
    let family = source["fontFamily"]
        .as_str()
        .or_else(|| source["font_family"].as_str())
        .filter(|s| !s.is_empty());
    if let Some(name) = family {
        style.insert("fontFamily".to_owned(), Value::String(name.to_owned()));
    } else if default_font {
        style.insert(
            "fontFamily".to_owned(),
            Value::String("Segoe UI".to_owned()),
        );
    }
    if let Some(raw_size) = source["fontSize"].as_str().filter(|s| !s.is_empty()) {
        style.insert("fontSize".to_owned(), Value::String(raw_size.to_owned()));
    } else if let Some(pt) = source["font_size_pt"]
        .as_f64()
        .or_else(|| source["fontSize"].as_f64())
        .filter(|n| n.is_finite() && (1.0..=400.0).contains(n))
    {
        let size = (pt * 100.0).round() / 100.0;
        style.insert("fontSize".to_owned(), Value::String(format!("{size}pt")));
    } else if default_font {
        style.insert("fontSize".to_owned(), Value::String("14px".to_owned()));
    }
    if source["bold"].as_bool() == Some(true) || source["fontWeight"].as_str() == Some("bold") {
        style.insert("fontWeight".to_owned(), Value::String("bold".to_owned()));
    }
    if source["italic"].as_bool() == Some(true) || source["fontStyle"].as_str() == Some("italic") {
        style.insert("fontStyle".to_owned(), Value::String("italic".to_owned()));
    }
    if source["underline"].as_bool() == Some(true)
        || source["textDecoration"].as_str() == Some("underline")
    {
        style.insert(
            "textDecoration".to_owned(),
            Value::String("underline".to_owned()),
        );
    }
    if let Some((hex, _)) = source["color"]
        .as_str()
        .or_else(|| source["text_color"].as_str())
        .and_then(pbir_format::parse_hex_color)
    {
        style.insert("color".to_owned(), Value::String(hex));
    }
    style
}

fn text_paragraph(text: &str) -> Value {
    json!({
        "textRuns": [
            {
                "value": text,
                "textStyle": {
                    "fontFamily": "Segoe UI",
                    "fontSize": "14px",
                },
            }
        ]
    })
}

fn styled_text_paragraph(text: &str, style_source: &Value) -> Value {
    let run_style = text_run_style(style_source, true);
    let mut para = Map::new();
    if let Some(align) = style_source["text_align"]
        .as_str()
        .or_else(|| style_source["horizontalTextAlignment"].as_str())
        .and_then(pbir_format::text_alignment_name)
    {
        para.insert(
            "horizontalTextAlignment".to_owned(),
            Value::String(align.to_owned()),
        );
    }
    para.insert(
        "textRuns".to_owned(),
        json!([{"value": text, "textStyle": Value::Object(run_style)}]),
    );
    Value::Object(para)
}

fn inline_binding<'a>(run: &Value, bindings: &'a [ResolvedBinding]) -> Option<&'a ResolvedBinding> {
    let name = run["measure_ref"].as_str()?.strip_prefix("measure:")?;
    bindings
        .iter()
        .find(|binding| binding.kind == "measure" && binding.name == name)
}

fn inline_measures(visual: &VisualPresentation, bindings: &[ResolvedBinding]) -> bool {
    let count = bindings.len();
    if !(1..=8).contains(&count)
        || (!visual.bindings.is_empty() && visual.bindings.len() != count)
        || !has_inline_value_roles(bindings)
        || bindings.iter().any(|binding| {
            let aggregation = binding.aggregation.as_deref().unwrap_or_default();
            binding.name.is_empty()
                || binding.table.is_empty()
                || (count > 1 && !aggregation.is_empty())
        })
    {
        return false;
    }
    let mut found = BTreeSet::new();
    for paragraph in visual.properties["paragraphs"]
        .as_array()
        .into_iter()
        .flatten()
    {
        if paragraph.get("textRuns").is_some() {
            return false;
        }
        for run in paragraph["runs"].as_array().into_iter().flatten() {
            if count > 1
                && (run.get("cases").is_some() || run.get("value").is_some_and(|v| !v.is_string()))
            {
                return false;
            }
            if run.get("measure_ref").is_some() {
                let Some(binding) = inline_binding(run, bindings) else {
                    return false;
                };
                if !found.insert(&binding.name) || run["text"] != "…" || run.get("value").is_some()
                {
                    return false;
                }
            }
        }
    }
    found.len() == count
}

fn has_inline_value_roles(bindings: &[ResolvedBinding]) -> bool {
    if bindings.iter().all(|b| b.role == "value") {
        return true;
    }
    bindings.iter().any(|b| b.role == "value")
        && (2..=bindings.len()).all(|i| {
            let role = format!("value_{i}");
            bindings.iter().any(|b| b.role == role)
        })
}

fn textbox_value(binding: &ResolvedBinding, id: &str) -> Value {
    let name = format!("{}.{}", binding.table, binding.name);
    let query = json!({
        "Version": 2, "From": [{"Name": "o", "Entity": binding.table, "Type": 0}],
        "Select": [{"Measure": {"Expression": {"SourceRef": {"Source": "o"}},
            "Property": binding.name}, "Name": name}]
    });
    let mut properties = json!({"expr": {"expr": {
        "Aggregation": {"Expression": {"Column": {"Expression": {"Subquery": {"Query": query}},
            "Property": name}}, "Function": 3},
        "Annotations": {"NaturalLanguage": {"version": 1, "kind": "NaturalLanguage",
            "annotation": {"name": id, "utterance": binding.name}}}
    }}});
    if let Some(format) = binding.format_string.as_deref().filter(|s| !s.is_empty()) {
        properties["formatString"] = pbir_format::text_literal(&power_bi_format(format));
    }
    json!({"properties": properties, "selector": {"id": id}})
}

fn rich_paragraphs(
    visual: &VisualPresentation,
    bindings: &[ResolvedBinding],
    values: &mut Vec<Value>,
) -> Option<Vec<Value>> {
    let items = visual.properties["paragraphs"].as_array()?;
    let mut out = Vec::new();
    for item in items {
        let Some(runs_src) = item["textRuns"]
            .as_array()
            .or_else(|| item["runs"].as_array())
        else {
            continue;
        };
        let mut runs = Vec::new();
        for run in runs_src {
            let Some(val) = run["value"].as_str().or_else(|| run["text"].as_str()) else {
                continue;
            };
            let style_src = if run["textStyle"].is_object() {
                &run["textStyle"]
            } else {
                run
            };
            let mut run_obj = Map::new();
            let value = if let Some(binding) = inline_binding(run, bindings) {
                let id = if values.is_empty() {
                    "Value".to_owned()
                } else {
                    format!("Value{}", values.len() + 1)
                };
                values.push(textbox_value(binding, &id));
                json!({"propertyIdentifier": {"objectName": "values", "propertyName": "expr"},
                    "selector": {"id": id}})
            } else {
                Value::String(val.to_owned())
            };
            run_obj.insert("value".to_owned(), value);
            run_obj.insert(
                "textStyle".to_owned(),
                Value::Object(text_run_style(style_src, true)),
            );
            if let Some(url) = run["url"].as_str().filter(|s| !s.is_empty()) {
                run_obj.insert("url".to_owned(), Value::String(url.to_owned()));
            }
            runs.push(Value::Object(run_obj));
        }
        if runs.is_empty() {
            continue;
        }
        let mut para = Map::new();
        if let Some(align) = item["horizontalTextAlignment"]
            .as_str()
            .or_else(|| item["align"].as_str())
            .and_then(pbir_format::text_alignment_name)
        {
            para.insert(
                "horizontalTextAlignment".to_owned(),
                Value::String(align.to_owned()),
            );
        }
        para.insert("textRuns".to_owned(), Value::Array(runs));
        out.push(Value::Object(para));
    }
    (!out.is_empty()).then_some(out)
}

fn paragraphs_objects(paragraphs: Vec<Value>) -> Value {
    json!([{"properties": {"paragraphs": paragraphs}}])
}

fn run_pixels(run: &Value) -> f64 {
    let size = run["textStyle"]["fontSize"].as_str().unwrap_or("");
    let (number, scale) = match size.strip_suffix("pt") {
        Some(number) => (number, 4.0 / 3.0),
        None => (size.trim_end_matches("px"), 1.0),
    };
    number
        .parse::<f64>()
        .map_or(DEFAULT_TEXT_PX, |number| number * scale)
}

fn text_height(objects: &Value, width: f64) -> f64 {
    let paragraphs = objects["general"][0]["properties"]["paragraphs"].as_array();
    let mut height = 0.0;
    for paragraph in paragraphs.into_iter().flatten() {
        let (mut line, mut length, mut breaks) = (0.0_f64, 0.0, 0.0);
        for run in paragraph["textRuns"].as_array().into_iter().flatten() {
            let text = run["value"].as_str().unwrap_or("");
            let pixels = run_pixels(run);
            line = line.max(pixels);
            length += text.chars().count() as f64 * pixels / 2.0;
            breaks += text.matches('\n').count() as f64;
        }
        height += line * LINE_HEIGHT * ((length / width).ceil().max(1.0) + breaks);
    }
    height
}

fn fit_text(visual: &VisualPresentation, objects: &Value, container: &mut Map<String, Value>) {
    let (width, height) = (visual.geometry.width, visual.geometry.height);
    let room = 2.0 * DEFAULT_PADDING_PX;
    if container.contains_key(VC_PADDING)
        || width <= room
        || height <= 0.0
        || text_height(objects, width - room) + room <= height
    {
        return;
    }
    let sides = ["top", "right", "bottom", "left"];
    let none = sides.map(|side| (side.to_owned(), pbir_format::literal_expr("0D")));
    container.insert(
        VC_PADDING.to_owned(),
        json!([{"properties": Map::from_iter(none)}]),
    );
}

fn textbox_fallback(
    vid: &str,
    visual: &VisualPresentation,
    reason: &str,
) -> Result<Value, ExportError> {
    let native = visual.properties["pbir_visual_type"].as_str().unwrap_or("");
    let name = match shown_title(visual) {
        "" if native.is_empty() => String::new(),
        "" => readable_title(native),
        title => title.to_owned(),
    };
    let text = if name.is_empty() {
        reason.to_owned()
    } else {
        format!("{name}\n{reason}")
    };
    textbox(vid, visual, text_paragraph(&text))
}

fn textbox(vid: &str, visual: &VisualPresentation, paragraph: Value) -> Result<Value, ExportError> {
    let objects = json!({"general": paragraphs_objects(vec![paragraph])});
    fixed_visual(vid, visual, "textbox", objects)
}

fn fixed_visual(
    vid: &str,
    visual: &VisualPresentation,
    visual_type: &str,
    objects: Value,
) -> Result<Value, ExportError> {
    let pos = position(visual)?;
    let mut visual_inner = Map::new();
    visual_inner.insert(
        "visualType".to_string(),
        Value::String(visual_type.to_string()),
    );
    let mut container = container_objects(visual, visual_type, false);
    if visual_type == "textbox" {
        fit_text(visual, &objects, &mut container);
    }
    visual_inner.insert("objects".to_string(), objects);
    if !container.is_empty() {
        visual_inner.insert(
            "visualContainerObjects".to_string(),
            Value::Object(container),
        );
    }
    let mut doc = Map::new();
    doc.insert(
        "$schema".to_string(),
        Value::String(SCHEMA_VISUAL.to_string()),
    );
    doc.insert("name".to_string(), Value::String(vid.to_string()));
    doc.insert("position".to_string(), pos);
    doc.insert("visual".to_string(), Value::Object(visual_inner));
    if !visual.is_visible {
        doc.insert("isHidden".to_string(), Value::Bool(true));
    }
    Ok(Value::Object(doc))
}

fn missing_required_role(
    visual_type: &str,
    qstate: &Map<String, Value>,
) -> Option<(&'static str, &'static str)> {
    if visual_type == "azureMap" && !qstate.contains_key("Category") {
        return Some((
            "mapa sin campo geográfico: degradado a textbox",
            MISSING_LOCATION,
        ));
    }
    if visual_type == "kpi" && !qstate.contains_key("Indicator") {
        return Some((
            "visual kpi sin medida principal: degradado a textbox",
            MISSING_VALUES,
        ));
    }
    if visual_type == "treemap" && !qstate.contains_key("Values") {
        return Some((
            "visual treemap sin medida de tamaño: degradado a textbox",
            MISSING_VALUES,
        ));
    }
    if visual_type == "scatterChart" && !qstate.contains_key("X") && !qstate.contains_key("Y") {
        return Some((
            "visual scatterChart sin ejes numéricos: degradado a textbox",
            MISSING_VALUES,
        ));
    }
    if matches!(
        visual_type,
        "clusteredBarChart"
            | "barChart"
            | "hundredPercentStackedBarChart"
            | "clusteredColumnChart"
            | "columnChart"
            | "hundredPercentStackedColumnChart"
            | "lineChart"
            | "areaChart"
            | "stackedAreaChart"
            | "hundredPercentStackedAreaChart"
            | "lineClusteredColumnComboChart"
            | "lineStackedColumnComboChart"
            | "ribbonChart"
            | "pieChart"
            | "donutChart"
            | "funnel"
            | "waterfallChart"
            | "gauge"
    ) && !qstate.contains_key("Y")
        && !qstate.contains_key("Y2")
    {
        return Some((
            "visual sin medida en eje de valores: degradado a textbox",
            MISSING_VALUES,
        ));
    }
    None
}

pub fn render_visual_json(
    page: &PagePresentation,
    visual: &VisualPresentation,
    resolved_bindings: &[ResolvedBinding],
    filters: &[Value],
) -> Result<(Value, Vec<String>), ExportError> {
    let mut notes = Vec::new();
    let intent = visual.intent.as_str();
    let vid = visual_id(&page.name, &visual.visual_id);
    if let Some(reason) = visual.properties["query_unavailable_reason"]
        .as_str()
        .filter(|s| !s.is_empty())
    {
        return Ok((
            textbox_fallback(&vid, visual, reason)?,
            vec![reason.to_owned()],
        ));
    }

    if is_button(visual) {
        return Ok((
            fixed_visual(&vid, visual, "actionButton", button_objects(visual, false))?,
            notes,
        ));
    }

    if is_page_navigator(visual) {
        let objects = navigator_objects(visual, None);
        return Ok((fixed_visual(&vid, visual, "pageNavigator", objects)?, notes));
    }

    if intent == "container" {
        notes.push("contenedor vacío: degradado a textbox".to_string());
        return Ok((textbox_fallback(&vid, visual, EMPTY_CONTAINER)?, notes));
    }

    let resource = image_resource(visual);
    if intent == "image" && resource.is_none() {
        let image = &visual.properties["image"];
        let Some(href) = image["href"].as_str() else {
            notes.push("imagen sin archivo disponible: degradada a textbox".to_string());
            return Ok((textbox_fallback(&vid, visual, MISSING_IMAGE)?, notes));
        };
        notes.push("página web aproximada como enlace en un textbox".to_string());
        let label = image["alt"].as_str().filter(|alt| !alt.is_empty());
        let mut paragraph = text_paragraph(label.unwrap_or(href));
        paragraph["textRuns"][0]["url"] = json!(href);
        return Ok((textbox(&vid, visual, paragraph)?, notes));
    }

    let Some((visual_type, is_native)) = visual_type_mapping(visual, resolved_bindings) else {
        notes.push(format!(
            "intent visual desconocido {}: degradado a textbox",
            py_repr_str(intent)
        ));
        return Ok((textbox_fallback(&vid, visual, UNKNOWN_TYPE)?, notes));
    };

    if !is_native {
        notes.push(format!(
            "intent {} aproximado como {}",
            py_repr_str(intent),
            py_repr_str(visual_type)
        ));
    }

    let pos = position(visual)?;
    let qstate = query_state(resolved_bindings, visual_type, intent, &mut notes);

    if qstate.is_empty() && !matches!(visual_type, "textbox" | "image" | "shape") {
        notes.push(format!(
            "visual {} sin bindings resueltos: degradado a textbox con bindings preservados",
            py_repr_str(intent)
        ));
        return Ok((textbox_fallback(&vid, visual, MISSING_FIELDS)?, notes));
    }

    if let Some((note, reason)) = missing_required_role(visual_type, &qstate) {
        notes.push(note.to_string());
        return Ok((textbox_fallback(&vid, visual, reason)?, notes));
    }

    let mut visual_inner = Map::new();
    visual_inner.insert(
        "visualType".to_string(),
        Value::String(visual_type.to_string()),
    );
    let (selections, filters): (Vec<&Value>, Vec<&Value>) =
        filters.iter().partition(|item| item["selection"] == true);
    let mut objects = match &resource {
        Some(name) => image_objects(
            name,
            visual.properties["image"]["fit"].as_str().unwrap_or(""),
        ),
        None => visual_objects(visual, visual_type, &qstate, &selections),
    };
    crate::labels::paint_labels(page, visual, visual_type, &mut objects);
    if let Some(explicit_labels) = display_style(visual)["show_data_labels"].as_bool() {
        if visual_type != "card" {
            objects.insert("labels".to_owned(), label_style(visual, explicit_labels));
        }
    } else if shows_labels(visual_type) && labelled_values(resolved_bindings).1 > 0 {
        objects.insert("labels".to_owned(), label_style(visual, true));
    }
    if let Some(rule) = color_rule(visual, visual_type, resolved_bindings, &qstate) {
        objects.insert(rule.object.to_owned(), color_scale(visual, &rule));
    } else if let Some(colors) = member_colors(visual, resolved_bindings, &qstate)
        .or_else(|| layer_colors(visual, resolved_bindings))
    {
        objects.insert("dataPoint".to_owned(), colors);
    } else if let Some(fill) = single_mark_color(visual) {
        objects.insert("dataPoint".to_owned(), fill);
    }
    if visual_type == "textbox" {
        let mut values = Vec::new();
        let paragraphs = rich_paragraphs(visual, resolved_bindings, &mut values);
        if !values.is_empty() {
            objects.insert("values".to_owned(), Value::Array(values));
        }
        if let Some(paragraphs) = paragraphs {
            objects.insert("general".to_owned(), paragraphs_objects(paragraphs));
        } else if !shown_title(visual).is_empty() {
            let style = display_style(visual);
            let paragraphs = visual
                .title
                .split('\n')
                .map(|line| styled_text_paragraph(line, style))
                .collect();
            objects.insert("general".to_owned(), paragraphs_objects(paragraphs));
        }
    } else if visual_type != "slicer" && !selections.is_empty() {
        objects.insert(
            "general".to_owned(),
            selections
                .iter()
                .map(|item| json!({"properties": {"filter": {"filter": item["filter"]}}}))
                .collect(),
        );
    }
    let objects = Value::Object(objects);
    let mut container = container_objects(visual, visual_type, resource.is_some());
    if visual_type == "textbox" {
        fit_text(visual, &objects, &mut container);
    }
    visual_inner.insert("objects".to_string(), objects);
    if !container.is_empty() {
        visual_inner.insert(
            "visualContainerObjects".to_string(),
            Value::Object(container),
        );
    }
    if !qstate.is_empty() {
        let has_rows = !visual.properties[SMALL_ROWS].is_null();
        let sort = sort_definition(resolved_bindings, visual_type, &qstate, has_rows);
        let mut query = json!({ "queryState": qstate });
        if visual.properties[EVERY_CATEGORY] == true && qstate.contains_key("Category") {
            query["queryState"]["Category"]["showAll"] = json!(true);
        }
        if let Some(sort) = sort {
            query["sortDefinition"] = sort;
        }
        visual_inner.insert("query".to_string(), query);
    }

    let mut visual_doc = Map::new();
    visual_doc.insert(
        "$schema".to_string(),
        Value::String(SCHEMA_VISUAL.to_string()),
    );
    visual_doc.insert("name".to_string(), Value::String(vid));
    visual_doc.insert("position".to_string(), pos);
    visual_doc.insert("visual".to_string(), Value::Object(visual_inner));
    if !visual.is_visible {
        visual_doc.insert("isHidden".to_string(), Value::Bool(true));
    }
    if !filters.is_empty() {
        visual_doc.insert("filterConfig".to_string(), json!({ "filters": filters }));
    }
    Ok((Value::Object(visual_doc), notes))
}

pub fn pbir_filter_name(parts: &[&str]) -> String {
    let joined = parts.join("\x1f");
    let digest = sha256_hex(joined.as_bytes());
    format!("Filter{}", &digest[..24])
}

#[derive(Clone, Copy)]
pub struct FilterTarget<'a> {
    pub kind: &'a str,
    pub entity: &'a str,
    pub property: &'a str,
    pub is_moment: bool,
}

fn moment_literal(text: &str) -> Result<Value, ExportError> {
    let shape: String = text
        .chars()
        .map(|c| if c.is_ascii_digit() { '0' } else { c })
        .collect();
    let (day, clock) = match shape.as_str() {
        "0000-00-00" => (text, "00:00:00"),
        "0000-00-00 00:00:00" | "0000-00-00T00:00:00" => (&text[..10], &text[11..]),
        _ => return Err(ExportError::value_error("invalid date literal")),
    };
    Ok(json!({ "Literal": { "Value": format!("datetime'{day}T{clock}'") } }))
}

pub fn pbir_literal(value: &Value) -> Result<Value, ExportError> {
    if decode_nonfinite_marker(value).is_some() {
        return Err(ExportError::value_error(
            "PBIR filter literals must be finite",
        ));
    }
    let token = match value {
        Value::Null => "null".to_string(),
        Value::Bool(true) => "true".to_string(),
        Value::Bool(false) => "false".to_string(),
        Value::Number(n) => match parse_json_number(n)? {
            ParsedNumber::Int(s) => format!("{}L", canonical_int_str(s)),
            ParsedNumber::Float(f) => format!("{}D", format_f64_python(f)?),
        },
        Value::String(s) => format!("'{}'", s.replace('\'', "''")),
        other => {
            return Err(ExportError::value_error(format!(
                "unsupported PBIR filter literal value: {other}"
            )));
        }
    };
    Ok(json!({ "Literal": { "Value": token } }))
}

fn pbir_target_expression(
    kind: &str,
    entity: &str,
    property_name: &str,
    source_alias: Option<&str>,
) -> Value {
    let source_ref = match source_alias {
        Some(alias) => json!({ "Source": alias }),
        None => json!({ "Entity": entity }),
    };
    let key = if kind == "measure" {
        "Measure"
    } else {
        "Column"
    };
    let mut outer = Map::new();
    outer.insert(
        key.to_string(),
        json!({
            "Expression": { "SourceRef": source_ref },
            "Property": property_name,
        }),
    );
    let field = Value::Object(outer);
    match aggregate_function(kind) {
        Some((function, _)) => {
            json!({"Aggregation": {"Expression": field, "Function": function}})
        }
        None => field,
    }
}

fn relative_condition(field: Value, values: &[Value]) -> Result<Value, &'static str> {
    use dataviz_relative_date::{End, INVALID, MAX_COUNT, parse_range};
    let [direction, count, unit, end] = values else {
        return Err(INVALID);
    };
    let direction = direction.as_str().ok_or(INVALID)?;
    let count = count.as_i64().ok_or(INVALID)?;
    let unit = unit.as_str().ok_or(INVALID)?;
    let end = match end {
        Value::Bool(today) => End::IncludeToday(*today),
        _ => End::LastPeriod(end.as_i64().ok_or(INVALID)?),
    };
    parse_range(direction, count, unit, end)?;
    let step = match unit {
        "day" => 0,
        "week" | "calendar_week" => 1,
        "month" | "calendar_month" => 2,
        "year" | "calendar_year" => 3,
        "calendar_week_monday" => {
            return Err("PBIR RelativeDate cannot specify a Monday week start");
        }
        _ => return Err("PBIR RelativeDate has no calendar quarter unit"),
    };
    let (direction, count, today) = match end {
        End::IncludeToday(today) => (direction, count, today),
        End::LastPeriod(last) => match (count, last) {
            (0, 0) => ("this", 1, true),
            (_, -1) => ("last", -count, false),
            (1, _) => ("next", last, false),
            (_, 0) if step == 0 => ("last", 1 - count, true),
            (0, _) if step == 0 => ("next", last + 1, true),
            _ => {
                return Err(
                    "PBIR RelativeDate requires this period or consecutive periods immediately before or after it",
                );
            }
        },
    };
    if count > MAX_COUNT {
        return Err("PBIR RelativeDate exceeds the supported 1000-period range");
    }
    let span = if unit.starts_with("calendar_") {
        step
    } else {
        0
    };
    let bound = |steps: &[(i64, i32)]| {
        let expr = steps.iter().fold(json!({"Now":{}}), |expr, (amount, unit)| {
            json!({"DateAdd":{"Expression":expr,"Amount":amount,"TimeUnit":unit}})
        });
        json!({"DateSpan":{"Expression":expr,"TimeUnit":span}})
    };
    let (low, high) = match (direction, today) {
        ("this", _) => (bound(&[]), bound(&[])),
        ("last", true) => (bound(&[(1, 0), (-count, step)]), bound(&[])),
        ("last", false) => (bound(&[(-count, step)]), bound(&[(-1, span)])),
        ("next", _) if span != 0 => (bound(&[(1, span)]), bound(&[(count, span)])),
        ("next", true) => (bound(&[]), bound(&[(count, step), (-1, 0)])),
        ("next", false) => (bound(&[(1, 0)]), bound(&[(1, 0), (count, step), (-1, 0)])),
        _ => return Err(INVALID),
    };
    Ok(json!({"Between":{"Expression":field,"LowerBound":low,"UpperBound":high}}))
}

pub fn pbir_filter_container(
    stable_key: &str,
    display_name: &str,
    target: &FilterTarget,
    operator: &str,
    values: &[Value],
) -> Result<(Option<Value>, Option<String>), ExportError> {
    let op = match operator {
        "equals" => "eq",
        "not_equals" => "ne",
        "greater_than" => "gt",
        "less_than" => "lt",
        "greater_than_or_equals" => "gte",
        "less_than_or_equals" => "lte",
        other => other,
    };
    let FilterTarget {
        kind,
        entity,
        property: property_name,
        is_moment,
    } = *target;
    let literal = |value: &Value| match value {
        Value::String(text) if is_moment => moment_literal(text),
        _ => pbir_literal(value),
    };
    let source_alias = "f";
    let top_field = pbir_target_expression(kind, entity, property_name, None);
    let where_field = pbir_target_expression(kind, entity, property_name, Some(source_alias));

    let (condition, filter_type) = match op {
        "relative_date" => {
            if kind != "column" {
                return Ok((
                    None,
                    Some("PBIR RelativeDate requires a date column".into()),
                ));
            }
            match relative_condition(where_field, values) {
                Ok(condition) => (condition, "RelativeDate"),
                Err(reason) => return Ok((None, Some(reason.to_owned()))),
            }
        }
        "in" | "not_in" if kind != "column" && values.len() > 2 => {
            return Ok((
                None,
                Some("a PBIR filter on a measure chooses at most two values".to_string()),
            ));
        }
        "eq" | "ne" | "in" | "not_in"
            if kind != "column"
                && (values.len() == 1 || (values.len() == 2 && matches!(op, "in" | "not_in"))) =>
        {
            let mut chosen = Value::Null;
            for value in values {
                let equal = json!({
                    "Comparison": {
                        "ComparisonKind": 0,
                        "Left": where_field,
                        "Right": literal(value)?,
                    }
                });
                chosen = if chosen.is_null() {
                    equal
                } else {
                    json!({ "Or": { "Left": chosen, "Right": equal } })
                };
            }
            let condition = if matches!(op, "ne" | "not_in") {
                json!({ "Not": { "Expression": chosen } })
            } else {
                chosen
            };
            (condition, "Advanced")
        }
        "eq" | "in" | "ne" | "not_in" => {
            if values.is_empty() {
                return Ok((None, Some("filter has no selected values".to_string())));
            }
            if matches!(op, "eq" | "ne") && values.len() != 1 {
                return Ok((
                    None,
                    Some(format!(
                        "operator {} requires exactly one value",
                        py_repr_str(op)
                    )),
                ));
            }
            let mut encoded_vals = Vec::with_capacity(values.len());
            for val in values {
                encoded_vals.push(vec![literal(val)?]);
            }
            let in_expr = json!({
                "In": {
                    "Expressions": [where_field],
                    "Values": encoded_vals,
                }
            });
            let cond = if matches!(op, "ne" | "not_in") {
                json!({ "Not": { "Expression": in_expr } })
            } else {
                in_expr
            };
            (cond, "Categorical")
        }
        "between" => {
            if values.len() != 2 {
                return Ok((
                    None,
                    Some("operator 'between' requires exactly two values".to_string()),
                ));
            }
            let cond = json!({
                "Between": {
                    "Expression": where_field,
                    "LowerBound": literal(&values[0])?,
                    "UpperBound": literal(&values[1])?,
                }
            });
            (cond, "Advanced")
        }
        "gt" | "gte" | "lt" | "lte" => {
            if values.len() != 1 {
                return Ok((
                    None,
                    Some(format!(
                        "operator {} requires exactly one value",
                        py_repr_str(op)
                    )),
                ));
            }
            let comparison_kind = match op {
                "gt" => 1,
                "gte" => 2,
                "lt" => 3,
                "lte" => 4,
                _ => 1,
            };
            let cond = json!({
                "Comparison": {
                    "ComparisonKind": comparison_kind,
                    "Left": where_field,
                    "Right": literal(&values[0])?,
                }
            });
            (cond, "Advanced")
        }
        "is_null" | "is_not_null" => {
            let comparison = json!({
                "Comparison": {
                    "ComparisonKind": 0,
                    "Left": where_field,
                    "Right": literal(&Value::Null)?,
                }
            });
            let cond = if op == "is_not_null" {
                json!({ "Not": { "Expression": comparison } })
            } else {
                comparison
            };
            (cond, "Advanced")
        }
        "contains" | "not_contains" | "starts_with" | "not_starts_with" => {
            if values.len() != 1 {
                return Ok((
                    None,
                    Some(format!(
                        "operator {} requires exactly one value",
                        py_repr_str(op)
                    )),
                ));
            }
            let expression_key = if op.contains("starts_with") {
                "StartsWith"
            } else {
                "Contains"
            };
            let mut predicate_inner = Map::new();
            predicate_inner.insert(
                expression_key.to_string(),
                json!({
                    "Left": where_field,
                    "Right": literal(&values[0])?,
                }),
            );
            let predicate = Value::Object(predicate_inner);
            let cond = if matches!(op, "not_contains" | "not_starts_with") {
                json!({ "Not": { "Expression": predicate } })
            } else {
                predicate
            };
            (cond, "Advanced")
        }
        "ends_with" | "not_ends_with" => {
            return Ok((
                None,
                Some("PBIR SemanticQuery 1.3.0 has no EndsWith expression".to_string()),
            ));
        }
        "top_n" => {
            return Ok((
                None,
                Some(
                    "TopN requires an order-by expression not present in the neutral FilterCondition"
                        .to_string(),
                ),
            ));
        }
        other => {
            return Ok((
                None,
                Some(format!(
                    "operator {} has no verified PBIR mapping",
                    py_repr_str(other)
                )),
            ));
        }
    };

    let dname = if display_name.is_empty() {
        property_name
    } else {
        display_name
    };
    let container = json!({
        "name": pbir_filter_name(&[stable_key, entity, property_name, op]),
        "displayName": dname,
        "field": top_field,
        "type": filter_type,
        "filter": {
            "Version": 2,
            "From": [{"Name": source_alias, "Entity": entity, "Type": 0}],
            "Where": [{"Condition": condition}],
        },
        "howCreated": "User",
    });
    Ok((Some(container), None))
}

pub(crate) fn ranking_filter(
    stable_key: &str,
    display_name: &str,
    [entity, column]: [&str; 2],
    count: u64,
    [kind, owner, ranked]: [&str; 3],
) -> Value {
    let shown = |alias| pbir_target_expression("column", entity, column, alias);
    let source = |alias: &str, name: &str| json!({"Name": alias, "Entity": name, "Type": 0});
    let mut sources = vec![source("f", entity)];
    let alias = if owner == entity {
        "f"
    } else {
        sources.push(source("m", owner));
        "m"
    };
    let mut selected = shown(Some("f"));
    selected["Name"] = json!("field");
    let query = json!({
        "Version": 2,
        "From": sources,
        "Select": [selected],
        "OrderBy": [{
            "Direction": 2,
            "Expression": pbir_target_expression(kind, owner, ranked, Some(alias)),
        }],
        "Top": count,
    });
    json!({
        "name": pbir_filter_name(&[stable_key, entity, column, "top_n"]),
        "displayName": display_name,
        "field": shown(None),
        "type": "TopN",
        "filter": {
            "Version": 2,
            "From": [
                {"Name": "subquery", "Expression": {"Subquery": {"Query": query}}, "Type": 2},
                source("f", entity),
            ],
            "Where": [{"Condition": {"In": {
                "Expressions": [shown(Some("f"))],
                "Table": {"SourceRef": {"Source": "subquery"}},
            }}}],
        },
        "howCreated": "User",
    })
}

#[cfg(test)]
mod binding_order_tests {
    use super::*;

    #[test]
    fn two_fields_with_one_name_are_told_apart() {
        let fields = [
            ("x_axis", "Bucket", ""),
            ("detail", "Code", "Country"),
            ("tooltip", "Country", ""),
        ];
        let bindings = fields.map(|(role, name, display_name)| ResolvedBinding {
            role: role.into(),
            kind: "column".into(),
            table: "T".into(),
            name: name.into(),
            display_name: display_name.into(),
            ..Default::default()
        });
        let state = query_state(&bindings, "tableEx", "", &mut Vec::new());
        let shown = state["Values"]["projections"].as_array().unwrap();
        let names: Vec<&Value> = shown.iter().map(|item| &item["nativeQueryRef"]).collect();
        assert_eq!(names, ["Bucket", "Country", "Country1"]);
        assert_eq!(shown[1]["displayName"], "Country");
    }

    #[test]
    fn values_follow_placement_and_lines_keep_binding_order() {
        let bindings = [("y_axis", "A", 2), ("y_axis_2", "B", 1)].map(|(role, name, position)| {
            ResolvedBinding {
                role: role.into(),
                kind: "measure".into(),
                table: "T".into(),
                name: name.into(),
                position,
                ..Default::default()
            }
        });
        for (kind, bucket, expected) in [
            ("tableEx", "Values", "T.B"),
            ("multiRowCard", "Values", "T.B"),
            ("lineChart", "Y", "T.A"),
        ] {
            let state = query_state(&bindings, kind, "", &mut Vec::new());
            assert_eq!(state[bucket]["projections"][0]["queryRef"], expected);
        }
    }
}
