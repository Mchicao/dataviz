use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::collections::HashMap;

pub const SCHEMA_VERSION: &str = "https://developer.microsoft.com/json-schemas/fabric/item/report/definition/versionMetadata/1.0.0/schema.json";
pub const SCHEMA_REPORT: &str = "https://developer.microsoft.com/json-schemas/fabric/item/report/definition/report/3.1.0/schema.json";
pub const SCHEMA_PAGES: &str = "https://developer.microsoft.com/json-schemas/fabric/item/report/definition/pagesMetadata/1.0.0/schema.json";
pub const SCHEMA_PAGE: &str = "https://developer.microsoft.com/json-schemas/fabric/item/report/definition/page/2.0.0/schema.json";
pub const SCHEMA_VISUAL: &str = "https://developer.microsoft.com/json-schemas/fabric/item/report/definition/visualContainer/2.5.0/schema.json";

const I64_BOUND: f64 = 9_223_372_036_854_775_808.0;

pub struct GeometryInput {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
    pub z_index: i64,
}

pub struct VisualInput {
    pub visual_id: String,
    pub intent: String,
    pub title: String,
    pub geometry: GeometryInput,
}

pub struct BindingInput {
    pub kind: String,
    pub table: String,
    pub name: String,
    pub aggregation: Option<String>,
}

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    const HEX: &[u8; 16] = b"0123456789abcdef";
    for byte in digest {
        out.push(HEX[(byte >> 4) as usize] as char);
        out.push(HEX[(byte & 0x0f) as usize] as char);
    }
    out
}

fn hex_id(parts: &[&str], length: usize) -> String {
    let joined = parts.join("\x1f");
    let digest = sha256_hex(joined.as_bytes());
    digest[..length].to_owned()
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

pub fn render_report_json(filters_annotation: &[Value]) -> Value {
    let mut doc = Map::new();
    doc.insert(
        "$schema".to_owned(),
        Value::String(SCHEMA_REPORT.to_owned()),
    );
    doc.insert(
        "themeCollection".to_owned(),
        json!({
            "baseTheme": {
                "name": "CY24SU10",
                "reportVersionAtImport": {
                    "visual": "1.8.97",
                    "report": "2.0.97",
                    "page": "1.3.97",
                },
                "type": "SharedResources",
            }
        }),
    );
    doc.insert(
        "settings".to_owned(),
        json!({
            "useStylableVisualContainerHeader": true,
            "useEnhancedTooltips": true,
            "useDefaultAggregateDisplayName": true,
        }),
    );
    if !filters_annotation.is_empty() {
        doc.insert(
            "filterConfig".to_owned(),
            json!({ "filters": filters_annotation }),
        );
    }
    Value::Object(doc)
}

pub fn render_pages_json(page_ids: &[String]) -> Value {
    let active = page_ids.first().cloned().unwrap_or_default();
    json!({
        "$schema": SCHEMA_PAGES,
        "pageOrder": page_ids,
        "activePageName": active,
    })
}

pub fn finite_trunc_i64(val: f64) -> Result<i64, &'static str> {
    if !val.is_finite() {
        return Err("non_finite_number");
    }
    let truncated = val.trunc();
    if !(-I64_BOUND..I64_BOUND).contains(&truncated) {
        return Err("int_overflow");
    }
    Ok(truncated as i64)
}

pub fn finite_round_even_i64(val: f64) -> Result<i64, &'static str> {
    if !val.is_finite() {
        return Err("non_finite_number");
    }
    let rounded = val.round_ties_even();
    if !(-I64_BOUND..I64_BOUND).contains(&rounded) {
        return Err("int_overflow");
    }
    Ok(rounded as i64)
}

pub fn render_page_json(
    page_name: &str,
    page_display_name: &str,
    width: i64,
    height: i64,
    pid: &str,
    bridge_filters: Option<&[Value]>,
    visual_interactions: Option<&[Value]>,
) -> Value {
    let display_name = if page_display_name.is_empty() {
        page_name
    } else {
        page_display_name
    };
    let mut doc = Map::new();
    doc.insert("$schema".to_owned(), Value::String(SCHEMA_PAGE.to_owned()));
    doc.insert("name".to_owned(), Value::String(pid.to_owned()));
    doc.insert(
        "displayName".to_owned(),
        Value::String(display_name.to_owned()),
    );
    doc.insert("width".to_owned(), json!(width));
    doc.insert("height".to_owned(), json!(height));
    doc.insert(
        "displayOption".to_owned(),
        Value::String("FitToPage".to_owned()),
    );
    if let Some(filters) = bridge_filters
        && !filters.is_empty()
    {
        doc.insert("filterConfig".to_owned(), json!({ "filters": filters }));
    }
    if let Some(interactions) = visual_interactions
        && !interactions.is_empty()
    {
        doc.insert("visualInteractions".to_owned(), json!(interactions));
    }
    Value::Object(doc)
}

fn visual_type_mapping(intent: &str) -> Option<(&'static str, bool)> {
    match intent {
        "bar" => Some(("clusteredBarChart", true)),
        "column" => Some(("clusteredColumnChart", true)),
        "line" => Some(("lineChart", true)),
        "area" => Some(("areaChart", true)),
        "scatter" => Some(("scatterChart", true)),
        "pie" => Some(("pieChart", true)),
        "donut" => Some(("doughnutChart", true)),
        "treemap" => Some(("treemap", true)),
        "map" => Some(("azureMap", true)),
        "table" => Some(("tableEx", true)),
        "pivot_matrix" => Some(("pivotTable", true)),
        "waterfall" => Some(("waterfallChart", true)),
        "slicer_filter" => Some(("slicer", true)),
        "text_box" => Some(("textbox", true)),
        "image" => Some(("image", true)),
        "kpi_card" => Some(("card", false)),
        "heatmap" => Some(("tableEx", false)),
        "gauge" => Some(("card", false)),
        "container" => Some(("group", false)),
        "custom_visual" => Some(("textbox", false)),
        _ => None,
    }
}

pub fn py_repr_str(value: &str, escapes: &HashMap<char, String>) -> String {
    let quote = if value.contains('\'') && !value.contains('"') {
        '"'
    } else {
        '\''
    };
    let mut out = String::with_capacity(value.len() + 2);
    out.push(quote);
    for ch in value.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c == quote => {
                out.push('\\');
                out.push(c);
            }
            c => {
                if let Some(escaped) = escapes.get(&c) {
                    out.push_str(escaped);
                } else if c.is_ascii_control() {
                    out.push_str(&format!("\\x{:02x}", c as u32));
                } else {
                    out.push(c);
                }
            }
        }
    }
    out.push(quote);
    out
}

fn position(geom: &GeometryInput) -> Result<Value, &'static str> {
    Ok(json!({
        "x": finite_round_even_i64(geom.x)?,
        "y": finite_round_even_i64(geom.y)?,
        "z": geom.z_index,
        "width": finite_round_even_i64(geom.width)?,
        "height": finite_round_even_i64(geom.height)?,
        "tabOrder": 0,
    }))
}

fn projection(binding: &BindingInput) -> Value {
    let source = json!({ "SourceRef": { "Entity": binding.table } });
    let (field, query_ref) = if binding.kind == "aggregation" {
        let function = match binding.aggregation.as_deref() {
            Some("sum") => 0,
            Some("avg") => 1,
            Some("count") => 2,
            Some("min") => 3,
            Some("max") => 4,
            _ => 0,
        };
        let aggregate_name = match function {
            0 => "Sum",
            1 => "Average",
            2 => "Count",
            3 => "Min",
            4 => "Max",
            _ => "Sum",
        };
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
    json!({
        "field": field,
        "queryRef": query_ref,
        "nativeQueryRef": binding.name,
        "active": true,
    })
}

fn query_state(resolved_bindings: &[BindingInput], visual_type: &str) -> Map<String, Value> {
    let projections: Vec<(&BindingInput, Value)> = resolved_bindings
        .iter()
        .filter(|b| matches!(b.kind.as_str(), "column" | "measure" | "aggregation"))
        .map(|b| (b, projection(b)))
        .collect();
    if projections.is_empty() {
        return Map::new();
    }
    if matches!(visual_type, "tableEx" | "pivotTable" | "slicer" | "card") {
        let items: Vec<Value> = projections.into_iter().map(|(_, p)| p).collect();
        let mut state = Map::new();
        state.insert("Values".to_owned(), json!({ "projections": items }));
        return state;
    }
    let categories: Vec<Value> = projections
        .iter()
        .filter(|(b, _)| b.kind == "column")
        .map(|(_, p)| p.clone())
        .collect();
    let values: Vec<Value> = projections
        .iter()
        .filter(|(b, _)| matches!(b.kind.as_str(), "measure" | "aggregation"))
        .map(|(_, p)| p.clone())
        .collect();
    let mut state = Map::new();
    let category_bucket = if visual_type == "treemap" {
        "Group"
    } else {
        "Category"
    };
    let value_bucket = if visual_type == "treemap" {
        "Values"
    } else if visual_type == "azureMap" {
        "Size"
    } else {
        "Y"
    };
    if !categories.is_empty() {
        state.insert(
            category_bucket.to_owned(),
            json!({ "projections": categories }),
        );
    }
    if !values.is_empty() {
        state.insert(value_bucket.to_owned(), json!({ "projections": values }));
    }
    if state.is_empty() && !projections.is_empty() {
        let items: Vec<Value> = projections.into_iter().map(|(_, p)| p).collect();
        state.insert("Values".to_owned(), json!({ "projections": items }));
    }
    state
}

fn visual_objects(visual_type: &str) -> Value {
    let hidden_axis_title = json!([
        {"properties": {"showAxisTitle": {"expr": {"Literal": {"Value": "false"}}}}}
    ]);
    if matches!(
        visual_type,
        "clusteredBarChart" | "clusteredColumnChart" | "lineChart" | "areaChart" | "scatterChart"
    ) {
        return json!({
            "categoryAxis": hidden_axis_title,
            "valueAxis": hidden_axis_title,
        });
    }
    if visual_type == "card" {
        return json!({
            "categoryLabels": [
                {"properties": {"show": {"expr": {"Literal": {"Value": "false"}}}}}
            ]
        });
    }
    json!({})
}

fn title_objects(title: &str) -> Option<Value> {
    if title.is_empty() {
        return None;
    }
    let text_lit = format!("'{title}'");
    Some(json!({
        "title": [
            {
                "properties": {
                    "text": {"expr": {"Literal": {"Value": text_lit}}},
                    "show": {"expr": {"Literal": {"Value": "true"}}},
                    "titleWrap": {"expr": {"Literal": {"Value": "true"}}},
                }
            }
        ],
        "subTitle": [
            {"properties": {"show": {"expr": {"Literal": {"Value": "false"}}}}}
        ],
    }))
}

fn textbox_fallback(vid: &str, visual: &VisualInput, reason: &str) -> Result<Value, &'static str> {
    let pos = position(&visual.geometry)?;
    let message = if visual.title.is_empty() {
        format!(
            "[bridge] visual neutro '{}' pendiente de autor\u{00c3}\u{00ad}a",
            visual.intent
        )
    } else {
        visual.title.clone()
    };
    Ok(json!({
        "$schema": SCHEMA_VISUAL,
        "name": vid,
        "position": pos,
        "visual": {
            "visualType": "textbox",
            "objects": {
                "general": [
                    {
                        "properties": {
                            "paragraphs": [
                                {
                                    "textRuns": [
                                        {
                                            "value": format!("{message}\n[{reason}]"),
                                            "textStyle": {
                                                "fontFamily": "Segoe UI",
                                                "fontSize": "14px",
                                            },
                                        }
                                    ]
                                }
                            ]
                        }
                    }
                ]
            },
        },
    }))
}

pub fn render_visual_json(
    page_name: &str,
    visual: &VisualInput,
    resolved_bindings: &[BindingInput],
    filters: Option<&[Value]>,
    escapes: &HashMap<char, String>,
) -> Result<(Value, Vec<String>), &'static str> {
    let mut notes = Vec::new();
    let intent = visual.intent.as_str();
    let vid = visual_id(page_name, &visual.visual_id);

    let Some((visual_type, is_native)) = visual_type_mapping(intent) else {
        let intent_repr = py_repr_str(intent, escapes);
        notes.push(format!(
            "intent visual desconocido {intent_repr}: degradado a textbox"
        ));
        let fallback = textbox_fallback(&vid, visual, &format!("unknown intent {intent_repr}"))?;
        return Ok((fallback, notes));
    };

    if !is_native {
        notes.push(format!(
            "intent {} aproximado como {}",
            py_repr_str(intent, escapes),
            py_repr_str(visual_type, escapes)
        ));
    }

    let pos = position(&visual.geometry)?;
    let qstate = query_state(resolved_bindings, visual_type);

    if qstate.is_empty() && !matches!(visual_type, "textbox" | "image" | "group") {
        notes.push(format!(
            "visual {} sin bindings resueltos: degradado a textbox con bindings preservados",
            py_repr_str(intent, escapes)
        ));
        return Ok((
            textbox_fallback(&vid, visual, "unresolved bindings")?,
            notes,
        ));
    }

    let mut visual_inner = Map::new();
    visual_inner.insert(
        "visualType".to_owned(),
        Value::String(visual_type.to_owned()),
    );
    visual_inner.insert("objects".to_owned(), visual_objects(visual_type));
    if let Some(t_objs) = title_objects(&visual.title) {
        visual_inner.insert("visualContainerObjects".to_owned(), t_objs);
    }
    if !qstate.is_empty() {
        visual_inner.insert("query".to_owned(), json!({ "queryState": qstate }));
    }

    let mut visual_doc = Map::new();
    visual_doc.insert(
        "$schema".to_owned(),
        Value::String(SCHEMA_VISUAL.to_owned()),
    );
    visual_doc.insert("name".to_owned(), Value::String(vid));
    visual_doc.insert("position".to_owned(), pos);
    visual_doc.insert("visual".to_owned(), Value::Object(visual_inner));
    if let Some(visual_filters) = filters
        && !visual_filters.is_empty()
    {
        visual_doc.insert(
            "filterConfig".to_owned(),
            json!({ "filters": visual_filters }),
        );
    }
    Ok((Value::Object(visual_doc), notes))
}
