use crate::canonical::{
    canonical_entity_and_fields_sha256, canonical_pg_three_ir_sha256, canonical_sha256_bounded,
};
use crate::protocol::{
    Budget, MODEL_SCHEMA_VERSION, PROTOCOL, PrescanStats, ProjectionError, SCHEMA_VERSION,
};
use serde::Serialize;
use serde_json::{Map, Value};
use std::collections::HashSet;
use std::time::{Duration, Instant};
use uuid::Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SourceKind {
    Sqlite,
    Postgres,
}

#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub struct PlannedAsset {
    pub schema_version: &'static str,
    pub asset_id: String,
    pub tenant_id: String,
    pub asset_kind: &'static str,
    pub natural_key: String,
    pub display_name: String,
    pub description: Option<String>,
    pub content_fingerprint: String,
    pub origin_kind: String,
    pub first_seen_at: String,
    pub last_seen_at: String,
    pub state: &'static str,
    pub created_by: String,
}

#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub struct PlannedSemanticEntity {
    pub schema_version: &'static str,
    pub entity_id: String,
    pub tenant_id: String,
    pub ir_version: String,
    pub node_path: String,
    pub entity_type: &'static str,
    pub grain: Option<String>,
    pub created_at: String,
    pub created_by: String,
}

#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub struct PlannedMetricEntry {
    pub schema_version: &'static str,
    pub metric_id: String,
    pub tenant_id: String,
    pub asset_id: String,
    pub ir_version: String,
    pub node_path: String,
    pub metric_checksum: String,
    pub owner: String,
    pub certification: &'static str,
    pub certified_by: Option<String>,
    pub certified_at: Option<String>,
    pub grain: Option<String>,
    pub default_filter_context: Option<Value>,
    pub created_at: String,
    pub created_by: String,
}

#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub struct ProjectionResponse {
    pub protocol: u32,
    pub status: &'static str,
    pub ir_checksum: String,
    pub semantic_asset: PlannedAsset,
    pub tables: Vec<PlannedAsset>,
    pub columns: Vec<PlannedAsset>,
    pub metric_assets: Vec<PlannedAsset>,
    pub semantic_entities: Vec<PlannedSemanticEntity>,
    pub metric_entries: Vec<PlannedMetricEntry>,
    pub formula_node_paths: Vec<String>,
    pub dimension_node_paths: Vec<String>,
}

const REQUEST_KEYS: &[&str] = &[
    "protocol",
    "source_kind",
    "tenant_id",
    "origin_kind",
    "created_by",
    "owner",
    "observed_at",
    "canonical_version_id",
    "expected_ir_version",
    "semantic_asset_id_override",
    "semantic_model",
    "presentation_ir",
    "interaction_ir",
];

const SEMANTIC_MODEL_KEYS: &[&str] = &[
    "schema_version",
    "name",
    "description",
    "entities",
    "relationships",
    "metrics",
    "parameters",
    "filters",
    "rls_intents",
];

const ENTITY_KEYS: &[&str] = &["name", "fields", "grain", "description", "hidden"];
const GRAIN_KEYS: &[&str] = &["fields", "description"];
const FIELD_KEYS: &[&str] = &[
    "name",
    "data_type",
    "is_key",
    "nullable",
    "hidden",
    "description",
    "source_column",
    "expression",
];
const RELATIONSHIP_KEYS: &[&str] = &[
    "name",
    "from_entity",
    "from_fields",
    "to_entity",
    "to_fields",
    "cardinality",
    "cross_filter",
    "active",
    "description",
    "join_key_mode",
];
const JOIN_KEY_MODES: &[&str] = &["exact", "date_part"];
const METRIC_KEYS: &[&str] = &[
    "name",
    "expression",
    "entity",
    "data_type",
    "format_string",
    "description",
    "hidden",
];
const PARAMETER_KEYS: &[&str] = &[
    "name",
    "data_type",
    "is_set",
    "default_value",
    "allowed_values",
    "expression",
    "description",
];
const FILTER_KEYS: &[&str] = &[
    "name",
    "target",
    "operator",
    "values",
    "applies_to",
    "description",
    "viewer_hidden",
    "viewer_locked",
];
const RLS_KEYS: &[&str] = &["name", "entity", "expression", "roles", "description"];
const EXPRESSION_KEYS: &[&str] = &[
    "kind",
    "value",
    "data_type",
    "name",
    "entity",
    "op",
    "distinct",
    "children",
];
const PRESENTATION_IR_KEYS: &[&str] = &[
    "schema_version",
    "doc_id",
    "title",
    "theme",
    "pages",
    "metadata",
];
const THEME_KEYS: &[&str] = &[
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
const ACCESSIBILITY_KEYS: &[&str] = &[
    "alt_text",
    "aria_label",
    "tab_index",
    "screen_reader_summary",
    "high_contrast_aware",
];
const PRESENTATION_PAGE_KEYS: &[&str] = &[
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
const VISUAL_KEYS: &[&str] = &[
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
const GEOMETRY_KEYS: &[&str] = &[
    "x",
    "y",
    "width",
    "height",
    "z_index",
    "layout_mode",
    "padding",
];
const DATA_BINDING_KEYS: &[&str] = &[
    "binding_id",
    "field_name",
    "role",
    "aggregation",
    "format_string",
    "display_name",
    "sort_order",
];
const INTERACTION_IR_KEYS: &[&str] = &[
    "schema_version",
    "doc_id",
    "global_filters",
    "pages",
    "metadata",
];
const INTERACTION_PAGE_KEYS: &[&str] = &[
    "page_id",
    "selections",
    "filters",
    "cross_filters",
    "drills",
    "tooltips",
    "navigations",
];
const SELECTION_KEYS: &[&str] = &[
    "selection_id",
    "source_visual_id",
    "target_field",
    "mode",
    "selected_values",
    "is_cleared_on_deselect",
];
const INTERACTION_FILTER_KEYS: &[&str] = &[
    "filter_id",
    "name",
    "target_field",
    "operator",
    "values",
    "scope",
    "target_visual_ids",
    "is_interactive_slicer",
];
const CROSS_FILTER_KEYS: &[&str] = &[
    "rule_id",
    "source_visual_id",
    "target_visual_ids",
    "behavior",
    "bidirectional",
];
const DRILL_KEYS: &[&str] = &[
    "drill_id",
    "target_visual_id",
    "hierarchy_levels",
    "current_level_index",
    "allow_drill_down",
    "allow_drill_up",
    "drill_through_page_id",
];
const TOOLTIP_KEYS: &[&str] = &[
    "tooltip_id",
    "source_visual_id",
    "kind",
    "fields",
    "target_page_id",
    "trigger",
];
const NAVIGATION_KEYS: &[&str] = &[
    "action_id",
    "trigger_source_id",
    "kind",
    "target_page_id",
    "target_url",
    "parameters",
];

const OPAQUE_PREFIX: &str = "Opaque DAX calculated column; neutral execution unavailable.";
const OPAQUE_MAX_SUFFIX_CHARS: usize = 4000 - 61;

struct ResourceTracker {
    deadline: Instant,
    work_units: usize,
    max_work_units: usize,
    memory_bytes: usize,
    max_memory_bytes: usize,
    output_bytes: usize,
    max_output_bytes: usize,
}

impl ResourceTracker {
    fn new(budget: &Budget, prescan: PrescanStats) -> Result<Self, ProjectionError> {
        let tracker = Self {
            deadline: Instant::now() + Duration::from_millis(budget.deadline_ms),
            work_units: prescan.work_units,
            max_work_units: budget.max_work_units,
            memory_bytes: prescan.estimated_memory_bytes,
            max_memory_bytes: budget.max_memory_bytes,
            output_bytes: 0,
            max_output_bytes: budget.max_output_bytes,
        };
        if tracker.work_units > tracker.max_work_units {
            return Err(ProjectionError::bounds(
                "work_budget_exceeded",
                "work unit budget exceeded",
            ));
        }
        if tracker.memory_bytes > tracker.max_memory_bytes {
            return Err(ProjectionError::bounds(
                "memory_budget",
                "estimated memory exceeds max_memory_bytes",
            ));
        }
        if budget.deadline_ms == 0 || Instant::now() >= tracker.deadline {
            return Err(ProjectionError::bounds(
                "deadline_exceeded",
                "planning exceeded deadline",
            ));
        }
        Ok(tracker)
    }

    fn tick(&mut self, units: usize) -> Result<(), ProjectionError> {
        self.work_units = self.work_units.saturating_add(units);
        if self.work_units > self.max_work_units {
            return Err(ProjectionError::bounds(
                "work_budget_exceeded",
                "planning exceeded work unit budget",
            ));
        }
        if self.work_units & 511 == 0 && Instant::now() >= self.deadline {
            return Err(ProjectionError::bounds(
                "deadline_exceeded",
                "planning exceeded deadline",
            ));
        }
        Ok(())
    }

    fn reserve_memory(&mut self, bytes: usize) -> Result<(), ProjectionError> {
        self.memory_bytes = self.memory_bytes.saturating_add(bytes);
        if self.memory_bytes > self.max_memory_bytes {
            return Err(ProjectionError::bounds(
                "memory_budget",
                "estimated memory exceeds max_memory_bytes",
            ));
        }
        Ok(())
    }

    fn reserve_output(&mut self, bytes: usize) -> Result<(), ProjectionError> {
        self.output_bytes = self.output_bytes.saturating_add(bytes);
        if self.output_bytes > self.max_output_bytes {
            return Err(ProjectionError::bounds(
                "output_bytes",
                "response exceeds max_output_bytes",
            ));
        }
        Ok(())
    }
}

fn check_allowed_keys(
    map: &Map<String, Value>,
    allowed: &[&str],
    code: &'static str,
) -> Result<(), ProjectionError> {
    for key in map.keys() {
        if !allowed.contains(&key.as_str()) {
            return Err(ProjectionError::invalid(
                code,
                "object contains unknown field",
            ));
        }
    }
    Ok(())
}

fn is_valid_tenant(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

fn is_valid_origin(value: &str) -> bool {
    matches!(value, "tableau" | "power_bi" | "unknown")
}

fn is_valid_node_path(value: &str) -> bool {
    let char_count = value.chars().count();
    (1..=512).contains(&char_count)
        && value.bytes().all(|b| {
            b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'/' | b'[' | b']' | b'-')
        })
}

fn is_valid_lowercase_uuid(value: &str) -> bool {
    if value.len() != 36 {
        return false;
    }
    for (idx, b) in value.bytes().enumerate() {
        if matches!(idx, 8 | 13 | 18 | 23) {
            if b != b'-' {
                return false;
            }
        } else if !matches!(b, b'0'..=b'9' | b'a'..=b'f') {
            return false;
        }
    }
    true
}

fn is_valid_sha256_hex(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn stable_uuid(parts: &[&str]) -> String {
    let joined = parts.join("\x1f");
    Uuid::new_v5(&Uuid::NAMESPACE_URL, joined.as_bytes())
        .hyphenated()
        .to_string()
}

fn require_object<'a>(
    value: &'a Value,
    code: &'static str,
) -> Result<&'a Map<String, Value>, ProjectionError> {
    value
        .as_object()
        .ok_or_else(|| ProjectionError::invalid(code, "expected JSON object"))
}

fn require_str<'a>(
    map: &'a Map<String, Value>,
    key: &str,
    code: &'static str,
) -> Result<&'a str, ProjectionError> {
    map.get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| ProjectionError::invalid(code, "missing or invalid string field"))
}

fn optional_str<'a>(
    map: &'a Map<String, Value>,
    key: &str,
    code: &'static str,
) -> Result<Option<&'a str>, ProjectionError> {
    match map.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(text)) => Ok(Some(text.as_str())),
        Some(_) => Err(ProjectionError::invalid(code, "expected string or null")),
    }
}

fn optional_description(
    map: &Map<String, Value>,
    key: &str,
) -> Result<Option<String>, ProjectionError> {
    match map.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(text)) => {
            if text.is_empty() {
                Ok(None)
            } else if text.chars().count() > 4000 {
                Err(ProjectionError::rejected(
                    "description_too_long",
                    "description exceeds 4000 chars",
                ))
            } else {
                Ok(Some(text.clone()))
            }
        }
        Some(_) => Err(ProjectionError::invalid(
            "invalid_description",
            "description must be a string",
        )),
    }
}

fn validate_principal(value: &str, code: &'static str) -> Result<(), ProjectionError> {
    if value.trim().is_empty() || value.chars().count() > 200 {
        return Err(ProjectionError::rejected(
            code,
            "principal must be a non-empty string (<= 200 chars)",
        ));
    }
    if value.contains('@') && value.contains(':') {
        return Err(ProjectionError::rejected(
            code,
            "principal must not contain embedded credentials",
        ));
    }
    Ok(())
}

fn validate_display_name(value: &str) -> Result<(), ProjectionError> {
    if value.trim().is_empty() || value.chars().count() > 512 {
        return Err(ProjectionError::rejected(
            "invalid_display_name",
            "display_name must be a non-empty string (<= 512 chars)",
        ));
    }
    Ok(())
}

fn validate_expression_ast(
    root: &Value,
    max_ast_depth: usize,
    tracker: &mut ResourceTracker,
) -> Result<(), ProjectionError> {
    let mut stack: Vec<(&Value, usize)> = vec![(root, 1)];
    while let Some((node, depth)) = stack.pop() {
        tracker.tick(1)?;
        if depth > max_ast_depth {
            return Err(ProjectionError::bounds(
                "ast_depth_exceeded",
                "expression exceeds max_ast_depth",
            ));
        }
        let obj = node.as_object().ok_or_else(|| {
            ProjectionError::invalid("invalid_expression", "expression node must be an object")
        })?;
        check_allowed_keys(obj, EXPRESSION_KEYS, "unknown_expression_field")?;
        let kind = obj.get("kind").and_then(Value::as_str).ok_or_else(|| {
            ProjectionError::invalid("invalid_expression", "expression node requires kind")
        })?;
        if kind.is_empty() {
            return Err(ProjectionError::invalid(
                "invalid_expression",
                "expression node kind must be non-empty",
            ));
        }
        if let Some(children) = obj.get("children") {
            let items = children.as_array().ok_or_else(|| {
                ProjectionError::invalid(
                    "invalid_expression",
                    "expression children must be an array",
                )
            })?;
            for child in items {
                stack.push((child, depth + 1));
            }
        }
    }
    Ok(())
}

fn validate_optional_subobject_keys(
    parent: &Map<String, Value>,
    key: &str,
    allowed: &[&str],
    invalid_code: &'static str,
    unknown_code: &'static str,
    tracker: &mut ResourceTracker,
) -> Result<Option<&'static str>, ProjectionError> {
    let Some(val) = parent.get(key) else {
        return Ok(None);
    };
    if val.is_null() {
        return Ok(None);
    }
    tracker.tick(1)?;
    let obj = require_object(val, invalid_code)?;
    check_allowed_keys(obj, allowed, unknown_code)?;
    Ok(Some("ok"))
}

fn validate_presentation_ir(
    pres_obj: &Map<String, Value>,
    tracker: &mut ResourceTracker,
) -> Result<(), ProjectionError> {
    tracker.tick(1)?;
    check_allowed_keys(pres_obj, PRESENTATION_IR_KEYS, "unknown_presentation_field")?;
    validate_optional_subobject_keys(
        pres_obj,
        "theme",
        THEME_KEYS,
        "invalid_presentation_theme",
        "unknown_presentation_theme_field",
        tracker,
    )?;
    if let Some(meta_val) = pres_obj.get("metadata")
        && !meta_val.is_null()
    {
        require_object(meta_val, "invalid_presentation_metadata")?;
    }
    let pages = pres_obj
        .get("pages")
        .and_then(Value::as_array)
        .ok_or_else(|| {
            ProjectionError::invalid("invalid_presentation", "presentation pages must be array")
        })?;
    for page_val in pages {
        tracker.tick(1)?;
        let page_obj = require_object(page_val, "invalid_presentation_page")?;
        check_allowed_keys(page_obj, PRESENTATION_PAGE_KEYS, "unknown_page_field")?;
        validate_optional_subobject_keys(
            page_obj,
            "theme",
            THEME_KEYS,
            "invalid_presentation_theme",
            "unknown_presentation_theme_field",
            tracker,
        )?;
        validate_optional_subobject_keys(
            page_obj,
            "accessibility",
            ACCESSIBILITY_KEYS,
            "invalid_accessibility",
            "unknown_accessibility_field",
            tracker,
        )?;
        if let Some(props_val) = page_obj.get("properties")
            && !props_val.is_null()
        {
            require_object(props_val, "invalid_page_properties")?;
        }
        if let Some(visuals_val) = page_obj.get("visuals")
            && !visuals_val.is_null()
        {
            let visuals = visuals_val.as_array().ok_or_else(|| {
                ProjectionError::invalid("invalid_visuals", "visuals must be an array")
            })?;
            for visual_val in visuals {
                tracker.tick(1)?;
                let visual_obj = require_object(visual_val, "invalid_visual")?;
                check_allowed_keys(visual_obj, VISUAL_KEYS, "unknown_visual_field")?;
                validate_optional_subobject_keys(
                    visual_obj,
                    "geometry",
                    GEOMETRY_KEYS,
                    "invalid_geometry",
                    "unknown_geometry_field",
                    tracker,
                )?;
                validate_optional_subobject_keys(
                    visual_obj,
                    "style",
                    THEME_KEYS,
                    "invalid_presentation_theme",
                    "unknown_presentation_theme_field",
                    tracker,
                )?;
                validate_optional_subobject_keys(
                    visual_obj,
                    "accessibility",
                    ACCESSIBILITY_KEYS,
                    "invalid_accessibility",
                    "unknown_accessibility_field",
                    tracker,
                )?;
                if let Some(props_val) = visual_obj.get("properties")
                    && !props_val.is_null()
                {
                    require_object(props_val, "invalid_visual_properties")?;
                }
                if let Some(bindings_val) = visual_obj.get("bindings")
                    && !bindings_val.is_null()
                {
                    let bindings = bindings_val.as_array().ok_or_else(|| {
                        ProjectionError::invalid("invalid_bindings", "bindings must be an array")
                    })?;
                    for binding_val in bindings {
                        tracker.tick(1)?;
                        let binding_obj = require_object(binding_val, "invalid_binding")?;
                        check_allowed_keys(
                            binding_obj,
                            DATA_BINDING_KEYS,
                            "unknown_binding_field",
                        )?;
                    }
                }
            }
        }
    }
    Ok(())
}

fn validate_interaction_filter_list(
    val: Option<&Value>,
    tracker: &mut ResourceTracker,
) -> Result<(), ProjectionError> {
    let Some(val) = val else {
        return Ok(());
    };
    if val.is_null() {
        return Ok(());
    }
    let items = val.as_array().ok_or_else(|| {
        ProjectionError::invalid("invalid_interaction", "filter list must be an array")
    })?;
    for item in items {
        tracker.tick(1)?;
        let obj = require_object(item, "invalid_interaction_filter")?;
        check_allowed_keys(obj, INTERACTION_FILTER_KEYS, "unknown_filter_field")?;
    }
    Ok(())
}

fn validate_interaction_ir(
    inter_obj: &Map<String, Value>,
    tracker: &mut ResourceTracker,
) -> Result<(), ProjectionError> {
    tracker.tick(1)?;
    check_allowed_keys(inter_obj, INTERACTION_IR_KEYS, "unknown_interaction_field")?;
    if let Some(meta_val) = inter_obj.get("metadata")
        && !meta_val.is_null()
    {
        require_object(meta_val, "invalid_interaction_metadata")?;
    }
    validate_interaction_filter_list(inter_obj.get("global_filters"), tracker)?;
    let pages = inter_obj
        .get("pages")
        .and_then(Value::as_array)
        .ok_or_else(|| {
            ProjectionError::invalid("invalid_interaction", "interaction pages must be array")
        })?;
    for page_val in pages {
        tracker.tick(1)?;
        let page_obj = require_object(page_val, "invalid_interaction_page")?;
        check_allowed_keys(page_obj, INTERACTION_PAGE_KEYS, "unknown_page_field")?;
        if let Some(val) = page_obj.get("selections")
            && !val.is_null()
        {
            let items = val.as_array().ok_or_else(|| {
                ProjectionError::invalid("invalid_selection", "selections must be an array")
            })?;
            for item in items {
                tracker.tick(1)?;
                let obj = require_object(item, "invalid_selection")?;
                check_allowed_keys(obj, SELECTION_KEYS, "unknown_selection_field")?;
            }
        }
        validate_interaction_filter_list(page_obj.get("filters"), tracker)?;
        if let Some(val) = page_obj.get("cross_filters")
            && !val.is_null()
        {
            let items = val.as_array().ok_or_else(|| {
                ProjectionError::invalid("invalid_cross_filter", "cross_filters must be an array")
            })?;
            for item in items {
                tracker.tick(1)?;
                let obj = require_object(item, "invalid_cross_filter")?;
                check_allowed_keys(obj, CROSS_FILTER_KEYS, "unknown_cross_filter_field")?;
            }
        }
        if let Some(val) = page_obj.get("drills")
            && !val.is_null()
        {
            let items = val.as_array().ok_or_else(|| {
                ProjectionError::invalid("invalid_drill", "drills must be an array")
            })?;
            for item in items {
                tracker.tick(1)?;
                let obj = require_object(item, "invalid_drill")?;
                check_allowed_keys(obj, DRILL_KEYS, "unknown_drill_field")?;
            }
        }
        if let Some(val) = page_obj.get("tooltips")
            && !val.is_null()
        {
            let items = val.as_array().ok_or_else(|| {
                ProjectionError::invalid("invalid_tooltip", "tooltips must be an array")
            })?;
            for item in items {
                tracker.tick(1)?;
                let obj = require_object(item, "invalid_tooltip")?;
                check_allowed_keys(obj, TOOLTIP_KEYS, "unknown_tooltip_field")?;
            }
        }
        if let Some(val) = page_obj.get("navigations")
            && !val.is_null()
        {
            let items = val.as_array().ok_or_else(|| {
                ProjectionError::invalid("invalid_navigation", "navigations must be an array")
            })?;
            for item in items {
                tracker.tick(1)?;
                let obj = require_object(item, "invalid_navigation")?;
                check_allowed_keys(obj, NAVIGATION_KEYS, "unknown_navigation_field")?;
                if let Some(params_val) = obj.get("parameters")
                    && !params_val.is_null()
                {
                    require_object(params_val, "invalid_navigation_parameters")?;
                }
            }
        }
    }
    Ok(())
}

fn validate_semantic_optional_collections(
    semantic_obj: &Map<String, Value>,
    max_ast_depth: usize,
    tracker: &mut ResourceTracker,
) -> Result<(), ProjectionError> {
    if let Some(params_val) = semantic_obj.get("parameters")
        && !params_val.is_null()
    {
        let params = params_val.as_array().ok_or_else(|| {
            ProjectionError::invalid("invalid_parameters", "parameters must be an array")
        })?;
        for param_val in params {
            tracker.tick(1)?;
            let param_obj = require_object(param_val, "invalid_parameter")?;
            check_allowed_keys(param_obj, PARAMETER_KEYS, "unknown_parameter_field")?;
            if let Some(expr_val) = param_obj.get("expression")
                && !expr_val.is_null()
            {
                validate_expression_ast(expr_val, max_ast_depth, tracker)?;
            }
        }
    }
    if let Some(filters_val) = semantic_obj.get("filters")
        && !filters_val.is_null()
    {
        let filters = filters_val.as_array().ok_or_else(|| {
            ProjectionError::invalid("invalid_filters", "filters must be an array")
        })?;
        for filter_val in filters {
            tracker.tick(1)?;
            let filter_obj = require_object(filter_val, "invalid_filter")?;
            check_allowed_keys(filter_obj, FILTER_KEYS, "unknown_filter_field")?;
            let target_val = filter_obj.get("target").ok_or_else(|| {
                ProjectionError::invalid("invalid_filter", "filter target is required")
            })?;
            validate_expression_ast(target_val, max_ast_depth, tracker)?;
        }
    }
    if let Some(rls_val) = semantic_obj.get("rls_intents")
        && !rls_val.is_null()
    {
        let intents = rls_val.as_array().ok_or_else(|| {
            ProjectionError::invalid("invalid_rls_intents", "rls_intents must be an array")
        })?;
        for intent_val in intents {
            tracker.tick(1)?;
            let intent_obj = require_object(intent_val, "invalid_rls_intent")?;
            check_allowed_keys(intent_obj, RLS_KEYS, "unknown_rls_field")?;
            let expr_val = intent_obj.get("expression").ok_or_else(|| {
                ProjectionError::invalid("invalid_rls_intent", "rls_intent expression is required")
            })?;
            validate_expression_ast(expr_val, max_ast_depth, tracker)?;
        }
    }
    Ok(())
}

fn grain_label(entity: &Map<String, Value>) -> Result<Option<String>, ProjectionError> {
    let Some(grain_val) = entity.get("grain") else {
        return Ok(None);
    };
    if grain_val.is_null() {
        return Ok(None);
    }
    let grain_obj = grain_val.as_object().ok_or_else(|| {
        ProjectionError::invalid("invalid_grain", "entity grain must be an object or null")
    })?;
    check_allowed_keys(grain_obj, GRAIN_KEYS, "unknown_grain_field")?;
    let fields = grain_obj
        .get("fields")
        .and_then(Value::as_array)
        .ok_or_else(|| {
            ProjectionError::invalid("invalid_grain", "grain.fields must be an array")
        })?;
    if fields.is_empty() {
        return Ok(None);
    }
    let mut parts = Vec::with_capacity(fields.len());
    for item in fields {
        let name = item.as_str().ok_or_else(|| {
            ProjectionError::invalid("invalid_grain", "grain field name must be a string")
        })?;
        if name.is_empty() {
            return Err(ProjectionError::invalid(
                "invalid_grain",
                "grain field name must be non-empty",
            ));
        }
        parts.push(name);
    }
    let joined = parts.join(",");
    if joined.chars().count() > 200 {
        return Err(ProjectionError::rejected(
            "grain_too_long",
            "entity grain label exceeds 200 chars",
        ));
    }
    Ok(Some(joined))
}

struct ProjectionContext<'a> {
    tenant_id: &'a str,
    origin_kind: &'a str,
    observed_at: &'a str,
    created_by: &'a str,
}

fn build_asset(
    ctx: &ProjectionContext<'_>,
    asset_id: String,
    asset_kind: &'static str,
    natural_key: String,
    display_name: String,
    description: Option<String>,
    content_fingerprint: String,
) -> PlannedAsset {
    PlannedAsset {
        schema_version: SCHEMA_VERSION,
        asset_id,
        tenant_id: ctx.tenant_id.to_owned(),
        asset_kind,
        natural_key,
        display_name,
        description,
        content_fingerprint,
        origin_kind: ctx.origin_kind.to_owned(),
        first_seen_at: ctx.observed_at.to_owned(),
        last_seen_at: ctx.observed_at.to_owned(),
        state: "active",
        created_by: ctx.created_by.to_owned(),
    }
}

pub fn plan_projection_with_stats(
    root: &Value,
    budget: &Budget,
    prescan: PrescanStats,
) -> Result<ProjectionResponse, ProjectionError> {
    let mut tracker = ResourceTracker::new(budget, prescan)?;

    let req = require_object(root, "invalid_request")?;
    check_allowed_keys(req, REQUEST_KEYS, "unknown_request_field")?;

    let protocol_val = req
        .get("protocol")
        .and_then(|v| v.as_u64())
        .ok_or_else(|| ProjectionError::invalid("invalid_protocol", "protocol must be integer"))?;
    if protocol_val != u64::from(PROTOCOL) {
        return Err(ProjectionError::unsupported(
            "unsupported_protocol",
            "unsupported protocol version",
        ));
    }

    let source_kind = match require_str(req, "source_kind", "invalid_source_kind")? {
        "sqlite" => SourceKind::Sqlite,
        "postgres" => SourceKind::Postgres,
        _ => {
            return Err(ProjectionError::unsupported(
                "unsupported_source_kind",
                "source_kind must be sqlite or postgres",
            ));
        }
    };

    let tenant_id = require_str(req, "tenant_id", "invalid_tenant")?;
    if !is_valid_tenant(tenant_id) {
        return Err(ProjectionError::rejected(
            "invalid_tenant",
            "tenant_id must match ^[A-Za-z0-9_-]{1,128}$",
        ));
    }

    let origin_kind = require_str(req, "origin_kind", "invalid_origin")?;
    if !is_valid_origin(origin_kind) {
        return Err(ProjectionError::rejected(
            "invalid_origin",
            "origin_kind is unsupported",
        ));
    }

    let created_by = require_str(req, "created_by", "invalid_created_by")?;
    validate_principal(created_by, "invalid_created_by")?;

    let owner = require_str(req, "owner", "invalid_owner")?;
    validate_principal(owner, "invalid_owner")?;

    let observed_at = require_str(req, "observed_at", "invalid_observed_at")?;
    if observed_at.trim().is_empty() || observed_at.len() > 64 {
        return Err(ProjectionError::invalid(
            "invalid_observed_at",
            "observed_at must be a bounded non-empty timestamp",
        ));
    }

    let canonical_version_id = optional_str(req, "canonical_version_id", "invalid_version_id")?;
    let expected_ir_version = optional_str(req, "expected_ir_version", "invalid_ir_version")?;
    if let Some(expected) = expected_ir_version
        && !is_valid_sha256_hex(expected)
    {
        return Err(ProjectionError::rejected(
            "invalid_ir_version",
            "expected_ir_version must be a 64-char lowercase hex SHA-256",
        ));
    }

    let semantic_asset_id_override =
        optional_str(req, "semantic_asset_id_override", "invalid_asset_override")?;
    if let Some(override_id) = semantic_asset_id_override
        && !is_valid_lowercase_uuid(override_id)
    {
        return Err(ProjectionError::invalid(
            "invalid_asset_override",
            "semantic_asset_id_override must be a lowercase UUID",
        ));
    }

    let semantic_val = req.get("semantic_model").ok_or_else(|| {
        ProjectionError::invalid("missing_semantic", "semantic_model is required")
    })?;
    let semantic_obj = require_object(semantic_val, "invalid_semantic")?;
    check_allowed_keys(semantic_obj, SEMANTIC_MODEL_KEYS, "unknown_semantic_field")?;

    let schema_ver = require_str(semantic_obj, "schema_version", "invalid_schema_version")?;
    if schema_ver != MODEL_SCHEMA_VERSION {
        return Err(ProjectionError::rejected(
            "incompatible_schema_version",
            "semantic_model schema_version is incompatible",
        ));
    }
    let model_name = require_str(semantic_obj, "name", "invalid_model_name")?;
    validate_display_name(model_name)?;
    let model_description = optional_description(semantic_obj, "description")?;

    let entities = semantic_obj
        .get("entities")
        .and_then(Value::as_array)
        .ok_or_else(|| ProjectionError::invalid("invalid_entities", "entities must be an array"))?;
    if entities.len() > budget.max_entities {
        return Err(ProjectionError::bounds(
            "too_many_entities",
            "entities exceed max_entities budget",
        ));
    }

    let relationships = semantic_obj
        .get("relationships")
        .and_then(Value::as_array)
        .ok_or_else(|| {
            ProjectionError::invalid("invalid_relationships", "relationships must be an array")
        })?;
    if relationships.len() > budget.max_relationships {
        return Err(ProjectionError::bounds(
            "too_many_relationships",
            "relationships exceed max_relationships budget",
        ));
    }

    let metrics = semantic_obj
        .get("metrics")
        .and_then(Value::as_array)
        .ok_or_else(|| ProjectionError::invalid("invalid_metrics", "metrics must be an array"))?;
    if metrics.len() > budget.max_metrics {
        return Err(ProjectionError::bounds(
            "too_many_metrics",
            "metrics exceed max_metrics budget",
        ));
    }

    let mut total_fields: usize = 0;
    for entity_val in entities {
        tracker.tick(1)?;
        let entity_obj = require_object(entity_val, "invalid_entity")?;
        check_allowed_keys(entity_obj, ENTITY_KEYS, "unknown_entity_field")?;
        let fields = entity_obj
            .get("fields")
            .and_then(Value::as_array)
            .ok_or_else(|| {
                ProjectionError::invalid("invalid_fields", "entity fields must be an array")
            })?;
        total_fields = total_fields.saturating_add(fields.len());
        if total_fields > budget.max_fields {
            return Err(ProjectionError::bounds(
                "too_many_fields",
                "fields exceed max_fields budget",
            ));
        }
    }

    validate_semantic_optional_collections(semantic_obj, budget.max_ast_depth, &mut tracker)?;

    let (pres_opt, inter_opt) = match source_kind {
        SourceKind::Sqlite => {
            if canonical_version_id.is_some() {
                return Err(ProjectionError::invalid(
                    "invalid_version_id",
                    "canonical_version_id is not supported for sqlite source",
                ));
            }
            if req.get("presentation_ir").is_some_and(|v| !v.is_null())
                || req.get("interaction_ir").is_some_and(|v| !v.is_null())
            {
                return Err(ProjectionError::invalid(
                    "unexpected_ir",
                    "presentation_ir and interaction_ir must be null for sqlite source",
                ));
            }
            (None, None)
        }
        SourceKind::Postgres => {
            let ver_id = canonical_version_id.ok_or_else(|| {
                ProjectionError::invalid(
                    "missing_version_id",
                    "canonical_version_id is required for postgres source",
                )
            })?;
            if ver_id.trim().is_empty() || ver_id.len() > 256 {
                return Err(ProjectionError::invalid(
                    "invalid_version_id",
                    "canonical_version_id must be a bounded non-empty string",
                ));
            }
            let pres_val = req.get("presentation_ir").ok_or_else(|| {
                ProjectionError::invalid("missing_presentation", "presentation_ir is required")
            })?;
            let inter_val = req.get("interaction_ir").ok_or_else(|| {
                ProjectionError::invalid("missing_interaction", "interaction_ir is required")
            })?;
            let pres_obj = require_object(pres_val, "invalid_presentation")?;
            let inter_obj = require_object(inter_val, "invalid_interaction")?;
            validate_presentation_ir(pres_obj, &mut tracker)?;
            validate_interaction_ir(inter_obj, &mut tracker)?;
            let pres_doc = require_str(pres_obj, "doc_id", "invalid_doc_id")?;
            let inter_doc = require_str(inter_obj, "doc_id", "invalid_doc_id")?;
            if pres_doc != inter_doc {
                return Err(ProjectionError::rejected(
                    "doc_id_mismatch",
                    "canonical version presentation/interaction document identity mismatch",
                ));
            }
            (Some(pres_val), Some(inter_val))
        }
    };

    let num_assets = 1usize
        .saturating_add(entities.len())
        .saturating_add(total_fields)
        .saturating_add(metrics.len());
    let num_semantic_entities = entities
        .len()
        .saturating_add(total_fields)
        .saturating_add(relationships.len());
    let num_metric_entries = metrics.len();

    let min_output_bytes = 256usize
        .saturating_add(num_assets.saturating_mul(320))
        .saturating_add(num_semantic_entities.saturating_mul(240))
        .saturating_add(num_metric_entries.saturating_mul(400));
    tracker.reserve_output(min_output_bytes)?;

    let planned_heap_bytes = num_assets
        .saturating_mul(480)
        .saturating_add(num_semantic_entities.saturating_mul(320))
        .saturating_add(num_metric_entries.saturating_mul(480))
        .saturating_add(total_fields.saturating_mul(48));
    tracker.reserve_memory(planned_heap_bytes)?;

    let ir_checksum = match source_kind {
        SourceKind::Sqlite => {
            let computed = canonical_sha256_bounded(
                semantic_val,
                true,
                tracker.deadline,
                &mut tracker.work_units,
                tracker.max_work_units,
                tracker.max_memory_bytes,
            )?;
            if let Some(expected) = expected_ir_version
                && expected != computed
            {
                return Err(ProjectionError::rejected(
                    "checksum_mismatch",
                    "ir_version does not match the canonical SemanticModel checksum",
                ));
            }
            computed
        }
        SourceKind::Postgres => {
            let pres_val = pres_opt.ok_or_else(|| {
                ProjectionError::invalid("missing_presentation", "presentation_ir is required")
            })?;
            let inter_val = inter_opt.ok_or_else(|| {
                ProjectionError::invalid("missing_interaction", "interaction_ir is required")
            })?;
            let computed = canonical_pg_three_ir_sha256(
                semantic_val,
                pres_val,
                inter_val,
                tracker.deadline,
                &mut tracker.work_units,
                tracker.max_work_units,
                tracker.max_memory_bytes,
            )?;
            if let Some(expected) = expected_ir_version
                && expected != computed
            {
                return Err(ProjectionError::rejected(
                    "checksum_mismatch",
                    "canonical version checksum does not match its durable three-IR content",
                ));
            }
            computed
        }
    };

    let ctx = ProjectionContext {
        tenant_id,
        origin_kind,
        observed_at,
        created_by,
    };
    let semantic_natural_key = format!("semantic:{ir_checksum}");
    let semantic_asset_id = match semantic_asset_id_override {
        Some(override_id) => override_id.to_owned(),
        None => match source_kind {
            SourceKind::Sqlite => {
                stable_uuid(&[tenant_id, "semantic_model", &semantic_natural_key])
            }
            SourceKind::Postgres => stable_uuid(&[tenant_id, "semantic_model", &ir_checksum]),
        },
    };
    let semantic_extra_bytes = model_name
        .len()
        .saturating_add(model_description.as_ref().map_or(0, String::len));
    tracker.reserve_output(semantic_extra_bytes)?;
    let semantic_asset = build_asset(
        &ctx,
        semantic_asset_id.clone(),
        "semantic_model",
        semantic_natural_key,
        model_name.to_owned(),
        model_description,
        ir_checksum.clone(),
    );

    let mut seen_entities: HashSet<&str> = HashSet::with_capacity(entities.len());
    let mut tables = Vec::with_capacity(entities.len());
    let mut columns = Vec::with_capacity(total_fields);
    let mut semantic_entities = Vec::with_capacity(num_semantic_entities);
    let mut formula_node_paths = Vec::new();
    let mut dimension_node_paths = Vec::new();

    for entity_val in entities {
        tracker.tick(1)?;
        let entity_obj = require_object(entity_val, "invalid_entity")?;
        let entity_name = require_str(entity_obj, "name", "invalid_entity_name")?;
        validate_display_name(entity_name)?;
        if !seen_entities.insert(entity_name) {
            return Err(ProjectionError::rejected(
                "duplicate_entity",
                "duplicate entity name in semantic model",
            ));
        }
        let table_path = format!("entities/{entity_name}");
        if !is_valid_node_path(&table_path) {
            return Err(ProjectionError::rejected(
                "invalid_natural_key",
                "natural key node_path contains disallowed characters",
            ));
        }
        let entity_desc = optional_description(entity_obj, "description")?;
        let entity_grain = grain_label(entity_obj)?;
        let fields = entity_obj
            .get("fields")
            .and_then(Value::as_array)
            .ok_or_else(|| {
                ProjectionError::invalid("invalid_fields", "entity fields must be an array")
            })?;

        let (table_fp, field_fps) = canonical_entity_and_fields_sha256(
            entity_obj,
            fields,
            tracker.deadline,
            &mut tracker.work_units,
            tracker.max_work_units,
            tracker.max_memory_bytes,
        )?;

        let table_key = format!("{semantic_asset_id}:{table_path}");
        let table_extra = table_key
            .len()
            .saturating_add(entity_name.len())
            .saturating_add(table_path.len())
            .saturating_add(entity_desc.as_ref().map_or(0, String::len))
            .saturating_add(entity_grain.as_ref().map_or(0, String::len));
        tracker.reserve_output(table_extra)?;
        tracker.reserve_memory(
            entity_desc.as_ref().map_or(0, String::len)
                + entity_grain.as_ref().map_or(0, String::len),
        )?;

        tables.push(build_asset(
            &ctx,
            stable_uuid(&[tenant_id, "table", &table_key]),
            "table",
            table_key,
            entity_name.to_owned(),
            entity_desc,
            table_fp,
        ));
        semantic_entities.push(PlannedSemanticEntity {
            schema_version: SCHEMA_VERSION,
            entity_id: stable_uuid(&[tenant_id, "semantic_entity", &ir_checksum, &table_path]),
            tenant_id: tenant_id.to_owned(),
            ir_version: ir_checksum.clone(),
            node_path: table_path,
            entity_type: "table",
            grain: entity_grain,
            created_at: observed_at.to_owned(),
            created_by: created_by.to_owned(),
        });

        let mut seen_fields: HashSet<&str> = HashSet::with_capacity(fields.len());
        for (field_val, field_fp) in fields.iter().zip(field_fps) {
            tracker.tick(1)?;
            let field_obj = require_object(field_val, "invalid_field")?;
            check_allowed_keys(field_obj, FIELD_KEYS, "unknown_field_property")?;
            let field_name = require_str(field_obj, "name", "invalid_field_name")?;
            validate_display_name(field_name)?;
            if !seen_fields.insert(field_name) {
                return Err(ProjectionError::rejected(
                    "duplicate_field",
                    "duplicate field name in entity",
                ));
            }
            let field_path = format!("entities/{entity_name}/fields/{field_name}");
            if !is_valid_node_path(&field_path) {
                return Err(ProjectionError::rejected(
                    "invalid_natural_key",
                    "natural key node_path contains disallowed characters",
                ));
            }
            let raw_desc = optional_description(field_obj, "description")?;
            let expr_opt = match field_obj.get("expression") {
                None | Some(Value::Null) => None,
                Some(expr_val) => {
                    validate_expression_ast(expr_val, budget.max_ast_depth, &mut tracker)?;
                    Some(expr_val)
                }
            };
            let is_opaque =
                expr_opt.and_then(|v| v.get("kind")).and_then(Value::as_str) == Some("opaque");
            let column_desc = match source_kind {
                SourceKind::Sqlite if is_opaque => match raw_desc {
                    Some(ref text) => {
                        if text.chars().count() > OPAQUE_MAX_SUFFIX_CHARS {
                            return Err(ProjectionError::rejected(
                                "description_too_long",
                                "description exceeds 4000 chars",
                            ));
                        }
                        Some(format!("{OPAQUE_PREFIX} {text}"))
                    }
                    None => Some(OPAQUE_PREFIX.to_owned()),
                },
                _ => raw_desc,
            };

            let field_key = format!("{semantic_asset_id}:{field_path}");
            let field_extra = field_key
                .len()
                .saturating_add(field_name.len())
                .saturating_add(field_path.len().saturating_mul(2))
                .saturating_add(column_desc.as_ref().map_or(0, String::len));
            tracker.reserve_output(field_extra)?;
            tracker.reserve_memory(column_desc.as_ref().map_or(0, String::len))?;

            columns.push(build_asset(
                &ctx,
                stable_uuid(&[tenant_id, "column", &field_key]),
                "column",
                field_key,
                field_name.to_owned(),
                column_desc,
                field_fp,
            ));
            semantic_entities.push(PlannedSemanticEntity {
                schema_version: SCHEMA_VERSION,
                entity_id: stable_uuid(&[tenant_id, "semantic_entity", &ir_checksum, &field_path]),
                tenant_id: tenant_id.to_owned(),
                ir_version: ir_checksum.clone(),
                node_path: field_path.clone(),
                entity_type: "column",
                grain: None,
                created_at: observed_at.to_owned(),
                created_by: created_by.to_owned(),
            });
            if source_kind == SourceKind::Sqlite {
                if expr_opt.is_none() {
                    dimension_node_paths.push(field_path);
                } else {
                    formula_node_paths.push(format!("{field_path}/expression"));
                }
            }
        }
    }

    let mut seen_rels: HashSet<&str> = HashSet::with_capacity(relationships.len());
    for rel_val in relationships {
        tracker.tick(1)?;
        let rel_obj = require_object(rel_val, "invalid_relationship")?;
        check_allowed_keys(rel_obj, RELATIONSHIP_KEYS, "unknown_relationship_field")?;
        if let Some(mode) = rel_obj.get("join_key_mode")
            && !mode
                .as_str()
                .is_some_and(|mode| JOIN_KEY_MODES.contains(&mode))
        {
            return Err(ProjectionError::invalid(
                "invalid_relationship",
                "relationship join_key_mode is not supported",
            ));
        }
        let rel_name = require_str(rel_obj, "name", "invalid_relationship_name")?;
        validate_display_name(rel_name)?;
        if !seen_rels.insert(rel_name) {
            return Err(ProjectionError::rejected(
                "duplicate_relationship",
                "duplicate relationship name in semantic model",
            ));
        }
        let rel_path = format!("relationships/{rel_name}");
        if !is_valid_node_path(&rel_path) {
            return Err(ProjectionError::rejected(
                "invalid_natural_key",
                "natural key node_path contains disallowed characters",
            ));
        }
        tracker.reserve_output(rel_path.len())?;
        semantic_entities.push(PlannedSemanticEntity {
            schema_version: SCHEMA_VERSION,
            entity_id: stable_uuid(&[tenant_id, "semantic_entity", &ir_checksum, &rel_path]),
            tenant_id: tenant_id.to_owned(),
            ir_version: ir_checksum.clone(),
            node_path: rel_path,
            entity_type: "relationship",
            grain: None,
            created_at: observed_at.to_owned(),
            created_by: created_by.to_owned(),
        });
    }

    let mut seen_metrics: HashSet<&str> = HashSet::with_capacity(metrics.len());
    let mut metric_assets = Vec::with_capacity(metrics.len());
    let mut metric_entries = Vec::with_capacity(metrics.len());
    for metric_val in metrics {
        tracker.tick(1)?;
        let metric_obj = require_object(metric_val, "invalid_metric")?;
        check_allowed_keys(metric_obj, METRIC_KEYS, "unknown_metric_field")?;
        let metric_name = require_str(metric_obj, "name", "invalid_metric_name")?;
        validate_display_name(metric_name)?;
        if !seen_metrics.insert(metric_name) {
            return Err(ProjectionError::rejected(
                "duplicate_metric",
                "duplicate metric name in semantic model",
            ));
        }
        let metric_expr = metric_obj.get("expression").ok_or_else(|| {
            ProjectionError::invalid("invalid_metric", "metric expression is required")
        })?;
        validate_expression_ast(metric_expr, budget.max_ast_depth, &mut tracker)?;
        let metric_path = format!("metrics/{metric_name}");
        if !is_valid_node_path(&metric_path) {
            return Err(ProjectionError::rejected(
                "invalid_natural_key",
                "natural key node_path contains disallowed characters",
            ));
        }
        let metric_desc = optional_description(metric_obj, "description")?;
        let metric_key = format!("{semantic_asset_id}:{metric_path}");
        let metric_fp = canonical_sha256_bounded(
            metric_val,
            false,
            tracker.deadline,
            &mut tracker.work_units,
            tracker.max_work_units,
            tracker.max_memory_bytes,
        )?;
        let metric_extra = metric_key
            .len()
            .saturating_add(metric_name.len())
            .saturating_add(metric_path.len())
            .saturating_add(metric_desc.as_ref().map_or(0, String::len));
        tracker.reserve_output(metric_extra)?;
        tracker.reserve_memory(metric_desc.as_ref().map_or(0, String::len))?;

        let metric_asset_id = stable_uuid(&[tenant_id, "metric", &metric_key]);
        metric_assets.push(build_asset(
            &ctx,
            metric_asset_id.clone(),
            "metric",
            metric_key,
            metric_name.to_owned(),
            metric_desc,
            metric_fp.clone(),
        ));
        metric_entries.push(PlannedMetricEntry {
            schema_version: SCHEMA_VERSION,
            metric_id: stable_uuid(&[tenant_id, "metric", &ir_checksum, &metric_path]),
            tenant_id: tenant_id.to_owned(),
            asset_id: metric_asset_id,
            ir_version: ir_checksum.clone(),
            node_path: metric_path,
            metric_checksum: metric_fp,
            owner: owner.to_owned(),
            certification: "none",
            certified_by: None,
            certified_at: None,
            grain: None,
            default_filter_context: None,
            created_at: observed_at.to_owned(),
            created_by: created_by.to_owned(),
        });
    }

    Ok(ProjectionResponse {
        protocol: PROTOCOL,
        status: "ok",
        ir_checksum,
        semantic_asset,
        tables,
        columns,
        metric_assets,
        semantic_entities,
        metric_entries,
        formula_node_paths,
        dimension_node_paths,
    })
}

pub fn plan_projection(
    root: &Value,
    budget: &Budget,
) -> Result<ProjectionResponse, ProjectionError> {
    plan_projection_with_stats(
        root,
        budget,
        PrescanStats {
            nodes: 0,
            estimated_memory_bytes: 0,
            work_units: 0,
        },
    )
}
