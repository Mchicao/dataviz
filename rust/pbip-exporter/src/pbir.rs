use crate::model::{
    ExportError, PagePresentation, ParsedNumber, VisualPresentation, canonical_int_str,
    decode_nonfinite_marker, format_f64_python, parse_json_number, py_repr_str, sha256_hex,
};
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;

pub const SCHEMA_VERSION: &str = "https://developer.microsoft.com/json-schemas/fabric/item/report/definition/versionMetadata/1.0.0/schema.json";
pub const SCHEMA_REPORT: &str = "https://developer.microsoft.com/json-schemas/fabric/item/report/definition/report/3.1.0/schema.json";
pub const SCHEMA_PAGES: &str = "https://developer.microsoft.com/json-schemas/fabric/item/report/definition/pagesMetadata/1.0.0/schema.json";
pub const SCHEMA_PAGE: &str = "https://developer.microsoft.com/json-schemas/fabric/item/report/definition/page/2.0.0/schema.json";
pub const SCHEMA_VISUAL: &str = "https://developer.microsoft.com/json-schemas/fabric/item/report/definition/visualContainer/2.5.0/schema.json";

#[derive(Debug, Clone)]
pub struct ResolvedBinding {
    pub role: String,
    pub kind: String,
    pub table: String,
    pub name: String,
    pub display_name: String,
    pub aggregation: Option<String>,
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

fn hex_id(parts: &[&str], length: usize) -> String {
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

pub fn render_report_json(filters_annotation: &[Value]) -> Value {
    let mut doc = Map::new();
    doc.insert(
        "$schema".to_string(),
        Value::String(SCHEMA_REPORT.to_string()),
    );
    doc.insert(
        "themeCollection".to_string(),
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

fn finite_i64(val: f64, label: &str) -> Result<i64, ExportError> {
    const LIMIT: f64 = 9_223_372_036_854_775_808.0;
    if !val.is_finite() || !(-LIMIT..LIMIT).contains(&val) {
        return Err(ExportError::value_error(format!(
            "{label} must be a finite number"
        )));
    }
    Ok(val as i64)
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
    doc.insert(
        "width".to_string(),
        json!(finite_i64(page.width, "page.width")?),
    );
    doc.insert(
        "height".to_string(),
        json!(finite_i64(page.height, "page.height")?),
    );
    doc.insert(
        "displayOption".to_string(),
        Value::String("FitToPage".to_string()),
    );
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
    Ok(json!({
        "x": finite_i64(geom.x.round_ties_even(), "visual.geometry.x")?,
        "y": finite_i64(geom.y.round_ties_even(), "visual.geometry.y")?,
        "z": geom.z_index,
        "width": finite_i64(geom.width.round_ties_even(), "visual.geometry.width")?,
        "height": finite_i64(geom.height.round_ties_even(), "visual.geometry.height")?,
        "tabOrder": 0,
    }))
}

fn projection(binding: &ResolvedBinding) -> Value {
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

fn query_state(resolved_bindings: &[ResolvedBinding], visual_type: &str) -> Map<String, Value> {
    let projections: Vec<(&ResolvedBinding, Value)> = resolved_bindings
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
        state.insert("Values".to_string(), json!({ "projections": items }));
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
            category_bucket.to_string(),
            json!({ "projections": categories }),
        );
    }
    if !values.is_empty() {
        state.insert(value_bucket.to_string(), json!({ "projections": values }));
    }
    if state.is_empty() && !projections.is_empty() {
        let items: Vec<Value> = projections.into_iter().map(|(_, p)| p).collect();
        state.insert("Values".to_string(), json!({ "projections": items }));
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

fn title_objects(visual: &VisualPresentation) -> Option<Value> {
    if visual.title.is_empty() {
        return None;
    }
    let text_lit = format!("'{}'", visual.title);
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

fn textbox_fallback(
    vid: &str,
    visual: &VisualPresentation,
    intent: &str,
    reason: &str,
) -> Result<Value, ExportError> {
    let pos = position(visual)?;
    let message = if visual.title.is_empty() {
        format!("[bridge] visual neutro '{intent}' pendiente de autor\u{00c3}\u{00ad}a")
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
    page: &PagePresentation,
    visual: &VisualPresentation,
    resolved_bindings: &[ResolvedBinding],
    filters: &[Value],
) -> Result<(Value, Vec<String>), ExportError> {
    let mut notes = Vec::new();
    let intent = visual.intent.as_str();
    let vid = visual_id(&page.name, &visual.visual_id);

    let Some((visual_type, is_native)) = visual_type_mapping(intent) else {
        notes.push(format!(
            "intent visual desconocido {}: degradado a textbox",
            py_repr_str(intent)
        ));
        let fallback = textbox_fallback(
            &vid,
            visual,
            intent,
            &format!("unknown intent {}", py_repr_str(intent)),
        )?;
        return Ok((fallback, notes));
    };

    if !is_native {
        notes.push(format!(
            "intent {} aproximado como {}",
            py_repr_str(intent),
            py_repr_str(visual_type)
        ));
    }

    let pos = position(visual)?;
    let qstate = query_state(resolved_bindings, visual_type);

    if qstate.is_empty() && !matches!(visual_type, "textbox" | "image" | "group") {
        notes.push(format!(
            "visual {} sin bindings resueltos: degradado a textbox con bindings preservados",
            py_repr_str(intent)
        ));
        return Ok((
            textbox_fallback(&vid, visual, intent, "unresolved bindings")?,
            notes,
        ));
    }

    let mut visual_inner = Map::new();
    visual_inner.insert(
        "visualType".to_string(),
        Value::String(visual_type.to_string()),
    );
    visual_inner.insert("objects".to_string(), visual_objects(visual_type));
    if let Some(t_objs) = title_objects(visual) {
        visual_inner.insert("visualContainerObjects".to_string(), t_objs);
    }
    if !qstate.is_empty() {
        visual_inner.insert("query".to_string(), json!({ "queryState": qstate }));
    }

    let mut visual_doc = Map::new();
    visual_doc.insert(
        "$schema".to_string(),
        Value::String(SCHEMA_VISUAL.to_string()),
    );
    visual_doc.insert("name".to_string(), Value::String(vid));
    visual_doc.insert("position".to_string(), pos);
    visual_doc.insert("visual".to_string(), Value::Object(visual_inner));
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
    Value::Object(outer)
}

pub fn pbir_filter_container(
    stable_key: &str,
    display_name: &str,
    kind: &str,
    entity: &str,
    property_name: &str,
    operator: &str,
    values: &[Value],
) -> Result<(Option<Value>, Option<String>), ExportError> {
    let op = match operator {
        "equals" => "eq",
        "not_equals" => "ne",
        "greater_than" => "gt",
        "less_than" => "lt",
        other => other,
    };
    let source_alias = "f";
    let top_field = pbir_target_expression(kind, entity, property_name, None);
    let where_field = pbir_target_expression(kind, entity, property_name, Some(source_alias));

    let (condition, filter_type) = match op {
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
                encoded_vals.push(vec![pbir_literal(val)?]);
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
                    "LowerBound": pbir_literal(&values[0])?,
                    "UpperBound": pbir_literal(&values[1])?,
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
                    "Right": pbir_literal(&values[0])?,
                }
            });
            (cond, "Advanced")
        }
        "is_null" | "is_not_null" => {
            let comparison = json!({
                "Comparison": {
                    "ComparisonKind": 0,
                    "Left": where_field,
                    "Right": pbir_literal(&Value::Null)?,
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
                    "Right": pbir_literal(&values[0])?,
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
