use crate::ir::{id_of, python_truthy};
use crate::model::{SemanticModel, Target};
use crate::value::{EngineError, ordered, py_repr, py_str, py_str_list, text};
pub use dataviz_custom_visual::{
    CUSTOM_VISUAL_SPEC_PROPERTY, CustomVisualSpec as CustomVisualCostSpec,
};
use dataviz_custom_visual::{Error, parse_spec};
use serde_json::Value;
use std::collections::{BTreeSet, HashMap, HashSet};

pub fn deleted_slicers(before: &Value, after: &Value) -> HashSet<String> {
    let mut removed: HashSet<_> = list(before, "pages")
        .iter()
        .flat_map(|page| list(page, "visuals"))
        .filter(|v| v["intent"] == "slicer_filter")
        .map(|v| text(v, "visual_id").to_owned())
        .collect();
    for visual in list(after, "pages")
        .iter()
        .flat_map(|page| list(page, "visuals"))
    {
        removed.remove(text(visual, "visual_id"));
    }
    removed
}

pub fn prune_slicer_conditions(interaction: &mut Value, removed: &HashSet<String>) {
    if removed.is_empty() {
        return;
    }
    let keep = |item: &Value| {
        let id = text(item, "filter_id");
        item["is_interactive_slicer"] != true
            || !(removed.contains(id)
                || id.rsplit_once("::").is_some_and(|(owner, n)| {
                    !n.is_empty()
                        && n.bytes().all(|b| b.is_ascii_digit())
                        && removed.contains(owner)
                }))
    };
    if let Some(filters) = interaction["global_filters"].as_array_mut() {
        filters.retain(keep);
    }
    for page in interaction["pages"].as_array_mut().into_iter().flatten() {
        if let Some(filters) = page["filters"].as_array_mut() {
            filters.retain(keep);
        }
    }
}

fn filter_targets(report: &Value) -> HashSet<String> {
    let mut targets = HashSet::new();
    for page in list(report, "pages") {
        targets.insert(format!("page:{}", text(page, "page_id").to_lowercase()));
        for visual in list(page, "visuals") {
            targets.insert(format!(
                "visual:{}",
                text(visual, "visual_id").to_lowercase()
            ));
        }
    }
    targets
}

pub fn prune_deleted_scopes(model: &mut SemanticModel, before: &Value, after: &Value) {
    let filters = &mut model.sections[Target::Filter.index()];
    if filters.is_empty() {
        return;
    }
    let mut deleted = filter_targets(before);
    for key in filter_targets(after) {
        deleted.remove(&key);
    }
    if deleted.is_empty() {
        return;
    }
    filters.retain_mut(|filter| {
        let Some(scopes) = filter["applies_to"].as_array_mut() else {
            return true;
        };
        if scopes.is_empty() {
            return true;
        }
        scopes.retain(|scope| {
            let token = scope.as_str().unwrap_or_default().trim().to_lowercase();
            let Some((prefix, id)) = token.split_once(':') else {
                return true;
            };
            !deleted.contains(&format!("{prefix}:{}", id.trim()))
        });
        !scopes.is_empty()
    });
}

enum Failure {
    Value(String),
    Type(String),
}

impl From<Error> for Failure {
    fn from(error: Error) -> Self {
        match error {
            Error::Type(message) => Self::Type(message),
            Error::Value(message) => Self::Value(message),
        }
    }
}

impl From<Failure> for EngineError {
    fn from(failure: Failure) -> Self {
        match failure {
            Failure::Value(message) => EngineError::rejected("coherence", message),
            Failure::Type(message) => EngineError::rejected("coherence_type", message),
        }
    }
}

type Checked<T> = Result<T, Failure>;

fn list<'a>(value: &'a Value, key: &str) -> &'a [Value] {
    value
        .get(key)
        .and_then(Value::as_array)
        .map_or(&[][..], Vec::as_slice)
}

fn ids<'a>(value: &'a Value, key: &str) -> impl Iterator<Item = &'a str> {
    list(value, key).iter().filter_map(Value::as_str)
}

fn sorted_missing<'a>(
    wanted: impl Iterator<Item = &'a str>,
    present: &HashSet<&str>,
) -> Vec<&'a str> {
    wanted
        .filter(|item| !present.contains(item))
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect()
}

fn page_reference_missing(value: &Value, pages: &HashMap<&str, &Value>) -> Checked<bool> {
    if !python_truthy(value) {
        return Ok(false);
    }
    match value {
        Value::String(page_id) => Ok(!pages.contains_key(page_id.as_str())),
        Value::Array(_) | Value::Object(_) => {
            let kind = if value.is_array() { "list" } else { "dict" };
            Err(Failure::Type(format!(
                "cannot use '{kind}' as a dict key (unhashable type: '{kind}')"
            )))
        }
        _ => Ok(true),
    }
}

fn check_page_links(presentation: &Value, interaction: &Value) -> Checked<()> {
    let (pres_doc, inter_doc) = (text(presentation, "doc_id"), text(interaction, "doc_id"));
    if !pres_doc.is_empty() && !inter_doc.is_empty() && pres_doc != inter_doc {
        return Err(Failure::Value(format!(
            "PresentationIR doc_id {} and InteractionIR doc_id {} do not match",
            py_str(pres_doc),
            py_str(inter_doc)
        )));
    }
    let mut pages: HashMap<&str, &Value> = HashMap::new();
    for page in list(presentation, "pages") {
        pages.insert(id_of(page, "page_id"), page);
    }
    let present: HashSet<&str> = pages.keys().copied().collect();
    let orphans = sorted_missing(
        list(interaction, "pages")
            .iter()
            .map(|page| id_of(page, "page_id")),
        &present,
    );
    if !orphans.is_empty() {
        return Err(Failure::Value(format!(
            "InteractionIR references nonexistent presentation page(s): {}",
            py_str_list(&orphans)
        )));
    }
    for page in list(interaction, "pages") {
        let page_id = id_of(page, "page_id");
        let visuals: HashSet<&str> = list(pages[page_id], "visuals")
            .iter()
            .map(|visual| id_of(visual, "visual_id"))
            .collect();
        let page_repr = py_str(page_id);
        for filter in list(page, "filters") {
            let orphans = sorted_missing(ids(filter, "target_visual_ids"), &visuals);
            if !orphans.is_empty() {
                return Err(Failure::Value(format!(
                    "Filter {} on page {page_repr} references nonexistent visual(s): {}",
                    py_str(id_of(filter, "filter_id")),
                    py_str_list(&orphans)
                )));
            }
        }
        for rule in list(page, "cross_filters") {
            let rule_id = py_str(id_of(rule, "rule_id"));
            let source = id_of(rule, "source_visual_id");
            if !visuals.contains(source) {
                return Err(Failure::Value(format!(
                    "Cross filter {rule_id} references nonexistent source visual {} on page {page_repr}",
                    py_str(source)
                )));
            }
            let orphans = sorted_missing(ids(rule, "target_visual_ids"), &visuals);
            if !orphans.is_empty() {
                return Err(Failure::Value(format!(
                    "Cross filter {rule_id} references nonexistent target visual(s): {} on page {page_repr}",
                    py_str_list(&orphans)
                )));
            }
        }
        for drill in list(page, "drills") {
            let drill_id = py_str(id_of(drill, "drill_id"));
            let target = id_of(drill, "target_visual_id");
            if !visuals.contains(target) {
                return Err(Failure::Value(format!(
                    "Drill {drill_id} references nonexistent target visual {} on page {page_repr}",
                    py_str(target)
                )));
            }
            let through = &drill["drill_through_page_id"];
            if page_reference_missing(through, &pages)? {
                return Err(Failure::Value(format!(
                    "Drill {drill_id} references nonexistent drill_through_page_id {}",
                    py_repr(through)
                )));
            }
        }
        for tooltip in list(page, "tooltips") {
            let tooltip_id = py_str(id_of(tooltip, "tooltip_id"));
            let source = id_of(tooltip, "source_visual_id");
            if !visuals.contains(source) {
                return Err(Failure::Value(format!(
                    "Tooltip {tooltip_id} references nonexistent source visual {} on page {page_repr}",
                    py_str(source)
                )));
            }
            let target = &tooltip["target_page_id"];
            if page_reference_missing(target, &pages)? {
                return Err(Failure::Value(format!(
                    "Tooltip {tooltip_id} references nonexistent target_page_id {}",
                    py_repr(target)
                )));
            }
        }
        for navigation in list(page, "navigations") {
            let target = &navigation["target_page_id"];
            if navigation["kind"] == "bookmark" && target.is_string() {
                continue;
            }
            if page_reference_missing(target, &pages)? {
                return Err(Failure::Value(format!(
                    "Navigation {} references nonexistent target_page_id {}",
                    py_str(id_of(navigation, "action_id")),
                    py_repr(target)
                )));
            }
        }
        for selection in list(page, "selections") {
            let source = id_of(selection, "source_visual_id");
            if !visuals.contains(source) {
                return Err(Failure::Value(format!(
                    "Selection {} references nonexistent source visual {} on page {page_repr}",
                    py_str(id_of(selection, "selection_id")),
                    py_str(source)
                )));
            }
        }
    }
    let all_visuals: HashSet<&str> = list(presentation, "pages")
        .iter()
        .flat_map(|page| list(page, "visuals"))
        .map(|visual| id_of(visual, "visual_id"))
        .collect();
    for filter in list(interaction, "global_filters") {
        let orphans = sorted_missing(ids(filter, "target_visual_ids"), &all_visuals);
        if !orphans.is_empty() {
            return Err(Failure::Value(format!(
                "Global filter {} references nonexistent visual(s): {}",
                py_str(id_of(filter, "filter_id")),
                py_str_list(&orphans)
            )));
        }
    }
    Ok(())
}

pub fn parse_custom_visual_cost_spec(raw: &Value) -> Result<CustomVisualCostSpec, EngineError> {
    parse_spec(raw).map_err(|error| match error {
        Error::Type(message) | Error::Value(message) => {
            EngineError::invalid("invalid_custom_visual_spec", message)
        }
    })
}

fn check_custom_visuals(presentation: &Value) -> Checked<()> {
    for page in list(presentation, "pages") {
        for visual in list(page, "visuals") {
            let raw_spec = &visual["properties"][CUSTOM_VISUAL_SPEC_PROPERTY];
            if raw_spec.is_null() {
                continue;
            }
            let visual_id = py_str(id_of(visual, "visual_id"));
            let page_id = py_str(id_of(page, "page_id"));
            if text(visual, "intent") != "custom_visual" {
                return Err(Failure::Value(format!(
                    "Visual {visual_id} on page {page_id} is not a custom_visual intent but carries {CUSTOM_VISUAL_SPEC_PROPERTY}"
                )));
            }
            let roles = parse_spec(raw_spec)?.roles;
            let bound: HashSet<&str> = list(visual, "bindings")
                .iter()
                .map(|binding| text(binding, "role"))
                .collect();
            let missing: Vec<&str> = roles
                .iter()
                .map(String::as_str)
                .filter(|role| !bound.contains(role))
                .collect();
            if !missing.is_empty() {
                return Err(Failure::Value(format!(
                    "Custom visual {visual_id} on page {page_id} references binding role(s) {} not present in its bindings",
                    py_str_list(&missing)
                )));
            }
        }
    }
    Ok(())
}

fn available_names(semantic: &SemanticModel) -> HashSet<String> {
    let mut names = HashSet::new();
    for entity in semantic.section(Target::Entity) {
        let entity_name = text(entity, "name");
        for field in list(entity, "fields") {
            let field_name = text(field, "name");
            names.insert(field_name.to_owned());
            names.insert(format!("{entity_name}.{field_name}"));
        }
    }
    for target in [Target::Metric, Target::Parameter] {
        for item in semantic.section(target) {
            names.insert(text(item, "name").to_owned());
        }
    }
    names
}

fn check_semantic_names(
    semantic: &SemanticModel,
    presentation: Option<&Value>,
    interaction: Option<&Value>,
) -> Checked<()> {
    let names = available_names(semantic);
    let unknown = |name: &str| !name.is_empty() && !names.contains(name);
    if let Some(presentation) = presentation {
        for page in list(presentation, "pages") {
            for visual in list(page, "visuals") {
                for binding in list(visual, "bindings") {
                    let field = text(binding, "field_name");
                    if unknown(field) {
                        return Err(Failure::Value(format!(
                            "Visual {} references nonexistent semantic field or metric {}",
                            py_str(id_of(visual, "visual_id")),
                            py_str(field)
                        )));
                    }
                }
            }
        }
    }
    if let Some(interaction) = interaction {
        for filter in list(interaction, "global_filters") {
            let field = text(filter, "target_field");
            if unknown(field) {
                return Err(Failure::Value(format!(
                    "Global filter {} references nonexistent semantic field {}",
                    py_str(id_of(filter, "filter_id")),
                    py_str(field)
                )));
            }
        }
        for page in list(interaction, "pages") {
            for filter in list(page, "filters") {
                let field = text(filter, "target_field");
                if unknown(field) {
                    return Err(Failure::Value(format!(
                        "Filter {} references nonexistent semantic field {}",
                        py_str(id_of(filter, "filter_id")),
                        py_str(field)
                    )));
                }
            }
            for selection in list(page, "selections") {
                let field = text(selection, "target_field");
                if unknown(field) {
                    return Err(Failure::Value(format!(
                        "Selection {} references nonexistent semantic field {}",
                        py_str(id_of(selection, "selection_id")),
                        py_str(field)
                    )));
                }
            }
        }
    }
    Ok(())
}

fn traversal_counts(presentation: Option<&Value>, interaction: Option<&Value>) -> Value {
    let pages = presentation.map_or(&[][..], |document| list(document, "pages"));
    let visuals = pages.iter().flat_map(|page| list(page, "visuals"));
    let bindings: usize = visuals
        .clone()
        .map(|visual| list(visual, "bindings").len())
        .sum();
    let count = |value: usize| Value::from(value as u64);
    ordered(vec![
        ("pages", count(pages.len())),
        ("visuals", count(visuals.count())),
        ("bindings", count(bindings)),
        (
            "interaction_pages",
            count(interaction.map_or(0, |document| list(document, "pages").len())),
        ),
        (
            "global_filters",
            count(interaction.map_or(0, |document| list(document, "global_filters").len())),
        ),
    ])
}

pub fn validate_coherence(
    semantic: &SemanticModel,
    presentation: Option<&Value>,
    interaction: Option<&Value>,
) -> Result<Value, EngineError> {
    if let (Some(presentation), Some(interaction)) = (presentation, interaction) {
        check_page_links(presentation, interaction)?;
    }
    if let Some(presentation) = presentation {
        check_custom_visuals(presentation)?;
    }
    check_semantic_names(semantic, presentation, interaction)?;
    Ok(traversal_counts(presentation, interaction))
}
