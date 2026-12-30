use crate::authoring::OpKind;
use crate::ir::{
    any_or_null, enum_or, flag_or, id_of, identifier, items, keyed_object, number_or, numeric,
    object, parsed_items, record, safe_properties, scalar_items, string_items, text_or,
};
use crate::presentation::{apply_identity, parse_kind};
use crate::safety::scan_properties;
use crate::value::{Budget, EngineError, Keyed, Object, check_keys, py_repr, py_str, string};
use serde_json::Value;
use std::collections::HashSet;

pub const INTERACTION_SCHEMA_VERSION: &str = "1.1.0";

const SELECTION_MODES: &[&str] = &["single", "multi", "range", "literal_list"];
const FILTER_OPERATORS: &[&str] = &[
    "equals",
    "not_equals",
    "in",
    "not_in",
    "greater_than",
    "less_than",
    "greater_than_or_equals",
    "less_than_or_equals",
    "between",
    "is_not_null",
    "relative_date",
    "contains",
    "not_contains",
    "starts_with",
    "not_starts_with",
    "ends_with",
    "not_ends_with",
    "top_n",
];
const SAVED_FILTER_OPERATORS: &[&str] = &[
    "in",
    "between",
    "greater_than",
    "greater_than_or_equals",
    "less_than",
    "less_than_or_equals",
];
const SAVED_FILTERS: &str = "active_filters";
const SAVED_SORTS: &str = "active_sorts";
const SORT_DIRECTIONS: &[&str] = &["asc", "desc"];
const SAVED_SORT_KEYS: &[&str] = &["visual_id", "sort_by"];
const SORT_KEY_KEYS: &[&str] = &["expression", "direction"];
const FILTER_SCOPES: &[&str] = &["visual", "page", "workbook"];
const CROSS_FILTER_BEHAVIORS: &[&str] = &["filter", "highlight", "none"];
const TOOLTIP_KINDS: &[&str] = &["default", "custom_fields", "report_page"];
const NAVIGATION_KINDS: &[&str] = &[
    "page_nav",
    "url_nav",
    "back",
    "bookmark",
    "clear_filters",
    "apply_filters",
];

pub const SELECTION_KEYS: &[&str] = &[
    "selection_id",
    "source_visual_id",
    "target_field",
    "mode",
    "selected_values",
    "is_cleared_on_deselect",
];
pub const FILTER_KEYS: &[&str] = &[
    "filter_id",
    "name",
    "target_field",
    "operator",
    "values",
    "scope",
    "target_visual_ids",
    "is_interactive_slicer",
];
pub const CROSS_FILTER_KEYS: &[&str] = &[
    "rule_id",
    "source_visual_id",
    "target_visual_ids",
    "behavior",
    "bidirectional",
];
pub const DRILL_KEYS: &[&str] = &[
    "drill_id",
    "target_visual_id",
    "hierarchy_levels",
    "current_level_index",
    "allow_drill_down",
    "allow_drill_up",
    "drill_through_page_id",
];
pub const TOOLTIP_KEYS: &[&str] = &[
    "tooltip_id",
    "source_visual_id",
    "kind",
    "fields",
    "target_page_id",
    "trigger",
];
pub const NAVIGATION_KEYS: &[&str] = &[
    "action_id",
    "trigger_source_id",
    "kind",
    "target_page_id",
    "target_url",
    "parameters",
];
pub const PAGE_KEYS: &[&str] = &[
    "page_id",
    "selections",
    "filters",
    "cross_filters",
    "drills",
    "tooltips",
    "navigations",
];
pub const DOCUMENT_KEYS: &[&str] = &[
    "schema_version",
    "doc_id",
    "global_filters",
    "pages",
    "metadata",
];
const OPERATION_KEYS: &[&str] = &["kind", "target", "name", "payload"];

fn parse_selection(raw: &Value) -> Result<Value, String> {
    let label = "selection contract";
    let object = keyed_object(raw, SELECTION_KEYS, label)?;
    Ok(record(vec![
        ("selection_id", identifier(object, "selection_id", label)?),
        (
            "source_visual_id",
            identifier(object, "source_visual_id", label)?,
        ),
        ("target_field", identifier(object, "target_field", label)?),
        (
            "mode",
            enum_or(object, "mode", SELECTION_MODES, Some("single"), label)?,
        ),
        (
            "selected_values",
            scalar_items(object, "selected_values", label)?,
        ),
        (
            "is_cleared_on_deselect",
            flag_or(object, "is_cleared_on_deselect", true, label)?,
        ),
    ]))
}

pub fn parse_filter_condition(raw: &Value) -> Result<Value, String> {
    let label = "filter condition";
    let object = keyed_object(raw, FILTER_KEYS, label)?;
    let operator = enum_or(object, "operator", FILTER_OPERATORS, None, label)?;
    let values = scalar_items(object, "values", label)?;
    if operator == "is_not_null" && values.as_array().is_none_or(|items| !items.is_empty()) {
        return Err("is_not_null requires an empty values array".into());
    }
    if operator == "relative_date" {
        let Some([Value::String(direction), count, Value::String(unit), end]) =
            values.as_array().map(Vec::as_slice)
        else {
            return Err("invalid relative_date values".into());
        };
        let count = count.as_i64().ok_or("invalid relative_date count")?;
        let end = match end {
            Value::Bool(today) => dataviz_relative_date::End::IncludeToday(*today),
            value => dataviz_relative_date::End::LastPeriod(
                value.as_i64().ok_or(dataviz_relative_date::INVALID)?,
            ),
        };
        dataviz_relative_date::parse_range(direction, count, unit, end)?;
    }
    Ok(record(vec![
        ("filter_id", identifier(object, "filter_id", label)?),
        ("name", text_or(object, "name", "", label)?),
        ("target_field", identifier(object, "target_field", label)?),
        ("operator", operator),
        ("values", values),
        (
            "scope",
            enum_or(object, "scope", FILTER_SCOPES, Some("page"), label)?,
        ),
        (
            "target_visual_ids",
            string_items(object, "target_visual_ids", label)?,
        ),
        (
            "is_interactive_slicer",
            flag_or(object, "is_interactive_slicer", false, label)?,
        ),
    ]))
}

#[test]
fn relative_dates_check_offsets_before_saving() {
    use serde_json::json;
    let check = |values: Value| {
        parse_filter_condition(
            &json!({"filter_id":"period","operator":"relative_date","target_field":"Calendar.Day","values":values}),
        )
    };
    let valid = json!(["periods", -2, "calendar_quarter", 0]);
    assert_eq!(check(valid.clone()).unwrap()["values"], valid);
    assert!(check(json!(["periods", 0, "calendar_month", false])).is_err());
    assert!(check(json!(["periods", 0, "calendar_month", 0.5])).is_err());
    assert!(check(json!(["periods", 1, "calendar_month", 0])).is_err());
}

fn parse_cross_filter(raw: &Value) -> Result<Value, String> {
    let label = "cross filter rule";
    let object = keyed_object(raw, CROSS_FILTER_KEYS, label)?;
    Ok(record(vec![
        ("rule_id", identifier(object, "rule_id", label)?),
        (
            "source_visual_id",
            identifier(object, "source_visual_id", label)?,
        ),
        (
            "target_visual_ids",
            string_items(object, "target_visual_ids", label)?,
        ),
        (
            "behavior",
            enum_or(
                object,
                "behavior",
                CROSS_FILTER_BEHAVIORS,
                Some("filter"),
                label,
            )?,
        ),
        (
            "bidirectional",
            flag_or(object, "bidirectional", false, label)?,
        ),
    ]))
}

fn parse_drill(raw: &Value) -> Result<Value, String> {
    let label = "drill spec";
    let object = keyed_object(raw, DRILL_KEYS, label)?;
    let level = number_or(object, "current_level_index", Value::from(0), label)?;
    if numeric(&level) < 0.0 || numeric(&level).is_nan() {
        return Err("drill spec current_level_index must be non-negative".to_owned());
    }
    Ok(record(vec![
        ("drill_id", identifier(object, "drill_id", label)?),
        (
            "target_visual_id",
            identifier(object, "target_visual_id", label)?,
        ),
        (
            "hierarchy_levels",
            string_items(object, "hierarchy_levels", label)?,
        ),
        ("current_level_index", level),
        (
            "allow_drill_down",
            flag_or(object, "allow_drill_down", true, label)?,
        ),
        (
            "allow_drill_up",
            flag_or(object, "allow_drill_up", true, label)?,
        ),
        (
            "drill_through_page_id",
            any_or_null(object, "drill_through_page_id"),
        ),
    ]))
}

fn parse_tooltip(raw: &Value) -> Result<Value, String> {
    let label = "tooltip spec";
    let object = keyed_object(raw, TOOLTIP_KEYS, label)?;
    Ok(record(vec![
        ("tooltip_id", identifier(object, "tooltip_id", label)?),
        (
            "source_visual_id",
            identifier(object, "source_visual_id", label)?,
        ),
        (
            "kind",
            enum_or(object, "kind", TOOLTIP_KINDS, Some("default"), label)?,
        ),
        ("fields", string_items(object, "fields", label)?),
        ("target_page_id", any_or_null(object, "target_page_id")),
        ("trigger", text_or(object, "trigger", "HOVER", label)?),
    ]))
}

fn parse_navigation(raw: &Value) -> Result<Value, String> {
    let label = "navigation action";
    let object = keyed_object(raw, NAVIGATION_KEYS, label)?;
    let mut saved = None;
    let mut sorts = None;
    if object.get("kind").and_then(Value::as_str) == Some("bookmark")
        && let Some(Value::Object(parameters)) = object.get("parameters")
    {
        flag_or(parameters, "resets_data", false, "bookmark parameters")?;
        for key in ["show", "hide", "reset_visuals"] {
            string_items(parameters, key, "bookmark parameters")?;
        }
        if parameters.contains_key(SAVED_FILTERS) {
            saved = Some(parse_saved_filters(parameters)?);
        }
        if parameters.contains_key(SAVED_SORTS) {
            sorts = Some(parse_saved_sorts(parameters)?);
        }
    }
    Ok(record(vec![
        ("action_id", identifier(object, "action_id", label)?),
        (
            "trigger_source_id",
            identifier(object, "trigger_source_id", label)?,
        ),
        (
            "kind",
            enum_or(object, "kind", NAVIGATION_KINDS, None, label)?,
        ),
        ("target_page_id", any_or_null(object, "target_page_id")),
        ("target_url", any_or_null(object, "target_url")),
        (
            "parameters",
            navigation_parameters(object, saved, sorts, "navigation parameters")?,
        ),
    ]))
}

fn navigation_parameters(
    object: &Object,
    saved: Option<Value>,
    sorts: Option<Value>,
    context: &str,
) -> Result<Value, String> {
    if saved.is_none() && sorts.is_none() {
        return safe_properties(object, "parameters", context);
    }
    let mut parameters = object["parameters"].clone();
    let parsed = [(SAVED_FILTERS, saved), (SAVED_SORTS, sorts)];
    for (name, _) in parsed.iter().filter(|(_, value)| value.is_some()) {
        parameters[*name] = Value::Null;
    }
    scan_properties(&parameters, context)?;
    for (name, value) in parsed {
        if let Some(value) = value {
            parameters[name] = value;
        }
    }
    Ok(parameters)
}

fn parse_saved_filters(parameters: &Object) -> Result<Value, String> {
    let label = "bookmark parameters";
    let filters = parsed_items(parameters, SAVED_FILTERS, label, parse_filter_condition)?;
    let items = filters.as_array().map(Vec::as_slice).unwrap_or_default();
    if items.is_empty() || parameters.get("resets_data") != Some(&Value::Bool(true)) {
        return Err("bookmark active_filters require filters and resets_data".into());
    }
    let mut ids = HashSet::new();
    for filter in items {
        let is_slicer = filter["is_interactive_slicer"] == true;
        let targets = filter["target_visual_ids"].as_array().map_or(0, Vec::len);
        let has_its_scope = if is_slicer {
            filter["scope"] == "page"
        } else {
            filter["scope"] == "visual" && targets == 1
        };
        let is_supported = filter["operator"]
            .as_str()
            .is_some_and(|operator| SAVED_FILTER_OPERATORS.contains(&operator));
        let has_values = filter["values"]
            .as_array()
            .is_some_and(|values| !values.is_empty());
        if !has_its_scope || !is_supported || !has_values {
            return Err("bookmark active_filters hold an unsupported filter".into());
        }
        if !ids.insert(id_of(filter, "filter_id")) {
            return Err("bookmark active_filters repeat a filter_id".into());
        }
    }
    Ok(filters)
}

fn is_sort_expression(expression: &Value) -> bool {
    let Some(object) = expression.as_object() else {
        return false;
    };
    let children = match object.get("children") {
        None => &[],
        Some(Value::Array(children)) => children.as_slice(),
        Some(_) => return false,
    };
    let is_plain = object.iter().all(|(key, value)| match key.as_str() {
        "kind" | "children" => true,
        "name" => value.as_str().is_some_and(|name| !name.is_empty()),
        "entity" | "data_type" => value.is_string(),
        "value" => value.is_null(),
        "op" => value == "",
        "distinct" => value == false,
        _ => false,
    });
    is_plain
        && object.contains_key("name")
        && match expression["kind"].as_str() {
            Some("field_ref" | "measure_ref") => children.is_empty(),
            Some("agg") => {
                matches!(children, [field] if field["kind"] == "field_ref" && is_sort_expression(field))
            }
            _ => false,
        }
}

fn parse_saved_sorts(parameters: &Object) -> Result<Value, String> {
    let label = "bookmark parameters";
    let saved = items(parameters, SAVED_SORTS, label)?;
    if saved.is_empty() || parameters.get("resets_data") != Some(&Value::Bool(true)) {
        return Err("bookmark active_sorts require a sort and resets_data".into());
    }
    let mut ids = HashSet::new();
    let mut sorts = Vec::with_capacity(saved.len());
    for sort in saved {
        let sort = keyed_object(sort, SAVED_SORT_KEYS, label)?;
        let id = identifier(sort, "visual_id", label)?;
        if !ids.insert(id.to_string()) {
            return Err("bookmark active_sorts repeat a visual_id".into());
        }
        let keys = items(sort, "sort_by", label)?;
        if keys.is_empty() {
            return Err("bookmark active_sorts require a sort_by list".into());
        }
        let keys = keys
            .iter()
            .map(|key| {
                let key = keyed_object(key, SORT_KEY_KEYS, label)?;
                let expression = match key.get("expression") {
                    Some(expression) if is_sort_expression(expression) => expression.clone(),
                    _ => return Err(format!("{label} sort by a field or a measure")),
                };
                Ok(record(vec![
                    ("expression", expression),
                    (
                        "direction",
                        enum_or(key, "direction", SORT_DIRECTIONS, None, label)?,
                    ),
                ]))
            })
            .collect::<Result<Vec<_>, String>>()?;
        sorts.push(record(vec![
            ("visual_id", id),
            ("sort_by", Value::Array(keys)),
        ]));
    }
    for sort in &sorts {
        scan_properties(sort, label)?;
    }
    Ok(Value::Array(sorts))
}

#[test]
fn bookmark_parameters_hold_only_typed_sorts() {
    use serde_json::json;
    let field = json!({"kind": "field_ref", "name": "Region", "entity": "Geo"});
    let navigation = |parameters: Value| {
        parse_navigation(
            &json!({"action_id": "a", "trigger_source_id": "b", "kind": "bookmark", "parameters": parameters}),
        )
    };
    let one = json!({"visual_id": "p::v", "sort_by": [{"expression": field, "direction": "desc"}]});
    let sorted = navigation(json!({"resets_data": true, "active_sorts": [one.clone()]})).unwrap();
    let by = |expression: Value| json!({"resets_data": true, "active_sorts": [{"visual_id": "p::v", "sort_by": [{"expression": expression, "direction": "asc"}]}]});
    let compiled = json!({"kind": "agg", "value": null, "data_type": "unknown", "name": "sum", "entity": "", "op": "", "distinct": false,
        "children": [{"kind": "field_ref", "value": null, "data_type": "unknown", "name": "Region", "entity": "Geo", "op": "", "distinct": false, "children": []}]});
    assert!(navigation(by(compiled.clone())).is_ok());
    let literal = json!({"kind": "literal", "value": "example"});
    let mut nested = compiled;
    nested["children"][0] = literal.clone();
    let valued = json!({"kind": "field_ref", "name": "Region", "value": "example"});
    for refused in [literal, nested, valued, json!({"kind": "measure_ref"})] {
        assert!(navigation(by(refused.clone())).is_err(), "{refused}");
    }
    assert_eq!(sorted["parameters"]["active_sorts"], json!([one]));
    for refused in [
        json!({"active_sorts": [one.clone()]}),
        json!({"resets_data": true, "active_sorts": []}),
        json!({"resets_data": true, "active_sorts": [{"visual_id": "p::v", "sort_by": []}]}),
        json!({"resets_data": true, "active_sorts": [{"visual_id": "", "sort_by": [{"expression": field, "direction": "asc"}]}]}),
        json!({"resets_data": true, "active_sorts": [{"visual_id": "p::v", "sort_by": [{"expression": field, "direction": "sideways"}]}]}),
        json!({"resets_data": true, "active_sorts": [{"visual_id": "p::v", "sort_by": [{"expression": field}]}]}),
        json!({"resets_data": true, "active_sorts": [{"visual_id": "p::v", "sort_by": [{"expression": "Name", "direction": "asc"}]}]}),
        json!({"resets_data": true, "active_sorts": [one.clone(), one]}),
        json!({"resets_data": true, "active_sorts": [{"visual_id": "p::v", "sort_by": [{"expression": {"query": "x"}, "direction": "asc"}]}]}),
        json!({"resets_data": true, "active_sorts": [{"visual_id": "p::v", "sort_by": [{"expression": field, "direction": "asc"}], "extra": 1}]}),
    ] {
        assert!(navigation(refused.clone()).is_err(), "{refused}");
    }
    let filtered = json!({"resets_data": true, "active_filters": [{"filter_id": "s", "name": "Region", "scope": "page", "is_interactive_slicer": true, "target_field": "Region", "operator": "in", "values": ["North"]}]});
    let filtered = navigation(filtered).unwrap();
    assert!(filtered["parameters"].get("active_sorts").is_none());
    assert!(sorted["parameters"].get("active_filters").is_none());
    let plain = navigation(json!({"resets_data": true})).unwrap();
    assert_eq!(plain["parameters"], json!({"resets_data": true}));
}

pub fn is_row_secured(semantic: &Value) -> bool {
    semantic["rls_intents"]
        .as_array()
        .is_none_or(|intents| !intents.is_empty())
}

fn carries_saved_filters(value: &Value) -> bool {
    value["parameters"].get(SAVED_FILTERS).is_some()
}

pub fn drop_saved_filters(value: &mut Value) -> bool {
    match value {
        Value::Array(items) => {
            let before = items.len();
            items.retain(|item| !carries_saved_filters(item));
            let mut is_changed = items.len() != before;
            for item in items {
                is_changed |= drop_saved_filters(item);
            }
            is_changed
        }
        Value::Object(entries) => {
            let mut is_changed = entries.shift_remove(SAVED_FILTERS).is_some();
            for item in entries.values_mut() {
                if carries_saved_filters(item) {
                    *item = Value::Null;
                    is_changed = true;
                } else {
                    is_changed |= drop_saved_filters(item);
                }
            }
            is_changed
        }
        _ => false,
    }
}

#[derive(Default)]
struct Contents {
    has_saved_filters: bool,
    has_model: bool,
    is_secured: bool,
}

impl Contents {
    fn read(&mut self, value: &Value) {
        match value {
            Value::Array(items) => items.iter().for_each(|item| self.read(item)),
            Value::Object(entries) => {
                self.has_saved_filters |= entries.contains_key(SAVED_FILTERS);
                if entries.contains_key("rls_intents") {
                    self.has_model = true;
                    self.is_secured |= is_row_secured(value);
                }
                entries.values().for_each(|item| self.read(item));
            }
            _ => {}
        }
    }
}

pub fn withhold_saved_filters(response: &mut Value) {
    let mut contents = Contents::default();
    contents.read(response);
    if contents.has_saved_filters && (contents.is_secured || !contents.has_model) {
        drop_saved_filters(response);
    }
}

#[test]
fn responses_keep_saved_filters_only_when_every_model_is_open() {
    use serde_json::json;
    let version = |intents: Value| {
        json!({"semantic":{"rls_intents":intents},"interaction":{"pages":[{"navigations":[
            {"kind":"bookmark","parameters":{"active_filters":[{"values":["Secret"]}]}}]}]}})
    };
    let open = version(json!([]));
    let secured = version(json!([{"name":"r"}]));
    let mut unknown = open.clone();
    unknown["semantic"] = json!({"id":"m"});
    for (response, is_kept) in [
        (open.clone(), true),
        (secured.clone(), false),
        (json!({"base":open,"candidate":secured}), false),
        (unknown, false),
    ] {
        let mut found = response.clone();
        withhold_saved_filters(&mut found);
        assert_eq!(found == response, is_kept, "{found}");
        assert_eq!(found.to_string().contains("Secret"), is_kept);
    }
}

#[test]
fn secured_documents_lose_every_saved_filter() {
    use serde_json::json;
    let action = |id: &str| json!({"action_id":id,"kind":"bookmark","parameters":{"resets_data":true,"active_filters":[{"values":["Secret"]}]}});
    let plain = json!({"action_id":"b","kind":"bookmark","parameters":{"resets_data":true}});
    let mut document = json!({
        "pages":[{"page_id":"p","navigations":[action("a"),plain,action("c")]}],
        "operations":[{"op":"add","value":action("d")},{"op":"set","path":"parameters","value":{"active_filters":["Secret"]}}],
    });
    assert!(drop_saved_filters(&mut document));
    assert_eq!(
        document,
        json!({
            "pages":[{"page_id":"p","navigations":[plain]}],
            "operations":[{"op":"add","value":null},{"op":"set","path":"parameters","value":{}}],
        })
    );
    assert!(!drop_saved_filters(&mut document));
    for (semantic, expected) in [
        (json!({"rls_intents":[]}), false),
        (json!({"rls_intents":[{"name":"r"}]}), true),
        (json!({}), true),
        (Value::Null, true),
    ] {
        assert_eq!(is_row_secured(&semantic), expected);
    }
}

pub fn parse_page_interactions(raw: &Value) -> Result<Value, String> {
    let label = "page interaction";
    let object = keyed_object(raw, PAGE_KEYS, label)?;
    Ok(record(vec![
        ("page_id", identifier(object, "page_id", label)?),
        (
            "selections",
            parsed_items(object, "selections", label, parse_selection)?,
        ),
        (
            "filters",
            parsed_items(object, "filters", label, parse_filter_condition)?,
        ),
        (
            "cross_filters",
            parsed_items(object, "cross_filters", label, parse_cross_filter)?,
        ),
        (
            "drills",
            parsed_items(object, "drills", label, parse_drill)?,
        ),
        (
            "tooltips",
            parsed_items(object, "tooltips", label, parse_tooltip)?,
        ),
        (
            "navigations",
            parsed_items(object, "navigations", label, parse_navigation)?,
        ),
    ]))
}

pub fn parse_interaction(raw: &Value) -> Result<Value, String> {
    let label = "interaction IR";
    let object = keyed_object(raw, DOCUMENT_KEYS, label)?;
    let received = object.get("schema_version").unwrap_or(&Value::Null);
    if received.as_str() != Some(INTERACTION_SCHEMA_VERSION) {
        return Err(format!(
            "Incompatible schema_version: expected {}, got {}",
            py_str(INTERACTION_SCHEMA_VERSION),
            py_repr(received)
        ));
    }
    Ok(record(vec![
        ("schema_version", string(INTERACTION_SCHEMA_VERSION)),
        ("doc_id", text_or(object, "doc_id", "", label)?),
        (
            "global_filters",
            parsed_items(object, "global_filters", label, parse_filter_condition)?,
        ),
        (
            "pages",
            parsed_items(object, "pages", label, parse_page_interactions)?,
        ),
        (
            "metadata",
            safe_properties(object, "metadata", "interaction metadata")?,
        ),
    ]))
}

pub fn validate_interaction(document: &Value) -> Result<(), String> {
    let mut page_ids = HashSet::new();
    for page in document["pages"].as_array().into_iter().flatten() {
        let page_id = id_of(page, "page_id");
        if !page_ids.insert(page_id) {
            return Err(format!("Duplicate page_id detected: {}", py_str(page_id)));
        }
    }
    let mut filter_ids = HashSet::new();
    for filter in document["global_filters"].as_array().into_iter().flatten() {
        let filter_id = id_of(filter, "filter_id");
        if !filter_ids.insert(filter_id) {
            return Err(format!(
                "Duplicate global filter_id detected: {}",
                py_str(filter_id)
            ));
        }
    }
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InteractionTarget {
    Page,
    GlobalFilter,
}

#[derive(Debug, Clone, PartialEq)]
pub struct InteractionOperation {
    pub kind: OpKind,
    pub target: InteractionTarget,
    pub name: String,
    pub payload: Option<Value>,
}

impl InteractionOperation {
    pub fn parse(raw: &Value) -> Result<Self, String> {
        let object = object(raw, "interaction operation")?;
        check_keys(object, OPERATION_KEYS, "interaction operation")?;
        let (Some(Value::String(kind)), Some(Value::String(target)), Some(Value::String(name))) =
            (object.get("kind"), object.get("target"), object.get("name"))
        else {
            return Err("interaction operation kind, target and name must be strings".to_owned());
        };
        let kind = parse_kind(kind, "interaction")?;
        let target = match target.as_str() {
            "page" => InteractionTarget::Page,
            "global_filter" => InteractionTarget::GlobalFilter,
            other => {
                return Err(format!(
                    "interaction op target not allowed: {}",
                    py_str(other)
                ));
            }
        };
        if name.is_empty() {
            return Err("interaction op name must be a non-empty string".to_owned());
        }
        let raw_payload = object.get("payload").unwrap_or(&Value::Null);
        let payload = match kind {
            OpKind::Remove if raw_payload.is_null() => None,
            OpKind::Remove => {
                return Err("remove interaction ops must not carry payload".to_owned());
            }
            _ => {
                let (parsed, key) = match target {
                    InteractionTarget::Page => (parse_page_interactions(raw_payload)?, "page_id"),
                    InteractionTarget::GlobalFilter => {
                        (parse_filter_condition(raw_payload)?, "filter_id")
                    }
                };
                if id_of(&parsed, key) != name {
                    return Err(format!(
                        "payload id {} must equal interaction op name {}",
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

pub fn materialize_interactions(
    document: &Value,
    operations: &[InteractionOperation],
    budget: &Budget,
) -> Result<Value, EngineError> {
    if operations.len() > budget.max_operations {
        return Err(EngineError::bounds(
            "operations",
            "request exceeds the operation budget",
        ));
    }
    let invariant = |message| EngineError::rejected("interaction_invariant", message);
    validate_interaction(document).map_err(invariant)?;
    let section = |key: &str| document[key].as_array().map_or(&[][..], Vec::as_slice);
    let mut pages = Keyed::new(section("pages"), "page_id");
    let mut filters = Keyed::new(section("global_filters"), "filter_id");
    for operation in operations {
        let payload = operation.payload.as_ref();
        match operation.target {
            InteractionTarget::Page => apply_identity(
                &mut pages,
                operation.kind,
                &operation.name,
                payload,
                &|name| format!("interaction page {}", py_str(name)),
            )?,
            InteractionTarget::GlobalFilter => apply_identity(
                &mut filters,
                operation.kind,
                &operation.name,
                payload,
                &|name| format!("global filter {}", py_str(name)),
            )?,
        }
    }
    let mut result = document.clone();
    result["global_filters"] = Value::Array(filters.into_items());
    result["pages"] = Value::Array(pages.into_items());
    validate_interaction(&result).map_err(invariant)?;
    Ok(result)
}
