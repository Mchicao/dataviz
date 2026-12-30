use std::collections::{BTreeSet, HashMap, HashSet};

use dataviz_semantic_authoring::interaction::parse_page_interactions;
use dataviz_semantic_authoring::ir::id_of;
use dataviz_semantic_authoring::value::{py_str, py_str_list, text};
use dataviz_semantic_authoring::{
    Budget, DEFAULT_BUDGET, EngineError, InteractionOperation, Operation, PresentationOperation,
    SemanticModel, Target, materialize, materialize_interactions, materialize_presentation,
    parse_interaction, parse_presentation,
};
use dataviz_service_core::{ServiceError, ServiceResult};
use serde_json::{Value, json};

use crate::canonical::{canonical_sha256, normalize_stored_numbers};
use crate::errors::publication_conflict;

const BUDGET: Budget = DEFAULT_BUDGET;

#[derive(Debug, Clone)]
pub struct CanonicalIr {
    pub semantic: SemanticModel,
    pub presentation: Value,
    pub interaction: Value,
}

#[derive(Debug, Clone)]
pub struct IrSnapshot {
    pub ir: CanonicalIr,
    pub payload: Value,
    pub checksum: String,
}

impl CanonicalIr {
    pub fn parse(
        semantic: &Value,
        presentation: &Value,
        interaction: &Value,
    ) -> Result<Self, String> {
        Ok(Self {
            semantic: SemanticModel::parse(semantic)?,
            presentation: parse_presentation(presentation)?,
            interaction: parse_interaction(interaction)?,
        })
    }

    pub fn payload(&self) -> Value {
        let mut payload = json!({
            "semantic": self.semantic.to_value(),
            "presentation": self.presentation,
            "interaction": self.interaction,
        });
        normalize_stored_numbers(&mut payload);
        payload
    }

    pub(crate) fn normalize_numbers(&mut self) {
        self.semantic
            .sections
            .iter_mut()
            .flatten()
            .chain([&mut self.presentation, &mut self.interaction])
            .for_each(normalize_stored_numbers);
    }

    pub fn snapshot(self) -> ServiceResult<IrSnapshot> {
        let payload = self.payload();
        let checksum = canonical_sha256(&payload)?;
        Ok(IrSnapshot {
            ir: self,
            payload,
            checksum,
        })
    }
}

pub fn items<'a>(value: &'a Value, key: &str) -> &'a [Value] {
    value
        .get(key)
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default()
}

fn orphans<'a>(targets: &'a [Value], known: &HashSet<&str>) -> BTreeSet<&'a str> {
    targets
        .iter()
        .filter_map(Value::as_str)
        .filter(|target| !known.contains(target))
        .collect()
}

fn listed(names: &BTreeSet<&str>) -> String {
    py_str_list(&names.iter().copied().collect::<Vec<_>>())
}

pub fn validate_cross_ir_consistency(ir: &CanonicalIr) -> ServiceResult<()> {
    if text(&ir.presentation, "doc_id") != text(&ir.interaction, "doc_id") {
        return Err(publication_conflict(
            "PresentationIR and InteractionIR belong to different documents.",
        ));
    }
    validate_interaction_targets(ir).map_err(ServiceError::bad_request)?;
    validate_bindings(ir).map_err(ServiceError::bad_request)
}

fn validate_interaction_targets(ir: &CanonicalIr) -> Result<(), String> {
    let pages: HashMap<&str, &Value> = items(&ir.presentation, "pages")
        .iter()
        .map(|page| (id_of(page, "page_id"), page))
        .collect();
    let interaction_pages = items(&ir.interaction, "pages");
    let orphan_pages: BTreeSet<&str> = interaction_pages
        .iter()
        .map(|page| id_of(page, "page_id"))
        .filter(|page| !pages.contains_key(page))
        .collect();
    if !orphan_pages.is_empty() {
        return Err(format!(
            "InteractionIR references nonexistent presentation page(s): {}",
            listed(&orphan_pages)
        ));
    }
    for page in interaction_pages {
        let Some(presented) = pages.get(id_of(page, "page_id")) else {
            continue;
        };
        let visuals: HashSet<&str> = items(presented, "visuals")
            .iter()
            .map(|visual| id_of(visual, "visual_id"))
            .collect();
        for filter in items(page, "filters") {
            let orphan = orphans(items(filter, "target_visual_ids"), &visuals);
            if !orphan.is_empty() {
                return Err(format!(
                    "Filter {} references nonexistent visual(s): {}",
                    py_str(text(filter, "filter_id")),
                    listed(&orphan)
                ));
            }
        }
        for rule in items(page, "cross_filters") {
            let source = text(rule, "source_visual_id");
            if !visuals.contains(source) {
                return Err(format!(
                    "Cross filter references nonexistent source visual {}",
                    py_str(source)
                ));
            }
            let orphan = orphans(items(rule, "target_visual_ids"), &visuals);
            if !orphan.is_empty() {
                return Err(format!(
                    "Cross filter references nonexistent target visual(s): {}",
                    listed(&orphan)
                ));
            }
        }
        for drill in items(page, "drills") {
            let target = text(drill, "target_visual_id");
            if !visuals.contains(target) {
                return Err(format!(
                    "Drill references nonexistent target visual {}",
                    py_str(target)
                ));
            }
            if let Some(through) = drill["drill_through_page_id"].as_str()
                && !through.is_empty()
                && !pages.contains_key(through)
            {
                return Err(format!(
                    "Drill references nonexistent drill_through_page_id {}",
                    py_str(through)
                ));
            }
        }
        for tooltip in items(page, "tooltips") {
            let source = text(tooltip, "source_visual_id");
            if !visuals.contains(source) {
                return Err(format!(
                    "Tooltip references nonexistent source visual {}",
                    py_str(source)
                ));
            }
        }
    }
    Ok(())
}

fn validate_bindings(ir: &CanonicalIr) -> Result<(), String> {
    let named: HashSet<&str> = [Target::Metric, Target::Parameter]
        .into_iter()
        .flat_map(|target| ir.semantic.section(target))
        .map(|item| text(item, "name"))
        .collect();
    let mut fields: HashMap<String, usize> = HashMap::new();
    for entity in ir.semantic.section(Target::Entity) {
        for field in items(entity, "fields") {
            let name = text(field, "name");
            *fields
                .entry(format!("{}.{name}", text(entity, "name")))
                .or_default() += 1;
            *fields.entry(name.to_owned()).or_default() += 1;
        }
    }
    if named.is_empty() && fields.is_empty() {
        return Ok(());
    }
    for page in items(&ir.presentation, "pages") {
        for visual in items(page, "visuals") {
            for binding in items(visual, "bindings") {
                let field = text(binding, "field_name");
                if field.is_empty() || named.contains(field) || fields.get(field) == Some(&1) {
                    continue;
                }
                return Err(format!(
                    "Visual {} references nonexistent semantic field or metric {}",
                    py_str(text(visual, "visual_id")),
                    py_str(field)
                ));
            }
        }
    }
    Ok(())
}

pub fn canonical_ir_snapshot(
    semantic: Option<&Value>,
    presentation: Option<&Value>,
    interaction: Option<&Value>,
) -> ServiceResult<IrSnapshot> {
    let (Some(semantic), Some(presentation), Some(interaction)) = (
        semantic.filter(|value| value.is_object()),
        presentation.filter(|value| value.is_object()),
        interaction.filter(|value| value.is_object()),
    ) else {
        return Err(publication_conflict(
            "The target version does not contain a complete canonical three-IR snapshot.",
        ));
    };
    let ir = CanonicalIr::parse(semantic, presentation, interaction).map_err(|_| {
        publication_conflict("The target version contains an invalid canonical IR snapshot.")
    })?;
    validate_cross_ir_consistency(&ir).map_err(|error| {
        publication_conflict(format!(
            "Canonical IR cross-references are inconsistent: {}",
            error.message
        ))
    })?;
    ir.snapshot()
}

fn engine_error(error: EngineError) -> ServiceError {
    ServiceError::bad_request(error.message)
}

pub(crate) fn keep_withheld_actions(
    base: &CanonicalIr,
    presentation: &Value,
    interaction: &mut Value,
) -> ServiceResult<()> {
    if base.semantic.section(Target::RlsIntent).is_empty() {
        return Ok(());
    }
    for stored_page in items(&base.interaction, "pages") {
        let page_id = id_of(stored_page, "page_id");
        let Some(presented) = items(presentation, "pages")
            .iter()
            .find(|page| id_of(page, "page_id") == page_id)
        else {
            continue;
        };
        let stored = items(stored_page, "navigations");
        let edited = items(interaction, "pages")
            .iter()
            .position(|page| id_of(page, "page_id") == page_id);
        let mut actions = edited.map_or_else(Vec::new, |index| {
            items(&interaction["pages"][index], "navigations").to_vec()
        });
        let is_replaced = |trigger: &str| {
            actions.iter().any(|action| {
                text(action, "trigger_source_id") == trigger
                    && !stored
                        .iter()
                        .any(|known| known["action_id"] == action["action_id"])
            })
        };
        let withheld: HashSet<&str> = stored
            .iter()
            .filter(|action| action["parameters"].get("active_filters").is_some())
            .filter(|action| {
                let trigger = text(action, "trigger_source_id");
                !is_replaced(trigger)
                    && items(presented, "visuals")
                        .iter()
                        .any(|visual| id_of(visual, "visual_id") == trigger)
            })
            .map(|action| id_of(action, "action_id"))
            .collect();
        let sent = actions.len();
        let mut next = 0;
        for action in stored {
            if let Some(index) = actions
                .iter()
                .position(|kept| kept["action_id"] == action["action_id"])
            {
                next = index + 1;
            } else if withheld.contains(id_of(action, "action_id")) {
                actions.insert(next, action.clone());
                next += 1;
            }
        }
        if actions.len() == sent {
            continue;
        }
        if let Some(index) = edited {
            interaction["pages"][index]["navigations"] = Value::Array(actions);
        } else if let Some(pages) = interaction["pages"].as_array_mut() {
            let page = json!({"page_id": page_id, "navigations": actions});
            pages.push(parse_page_interactions(&page).map_err(ServiceError::internal)?);
        }
    }
    Ok(())
}

pub fn materialize_authoring_candidate(
    base: &CanonicalIr,
    semantic_ops: &[Operation],
    presentation_ops: &[PresentationOperation],
    interaction_ops: &[InteractionOperation],
) -> ServiceResult<CanonicalIr> {
    let mut semantic = materialize(&base.semantic, semantic_ops, &BUDGET).map_err(engine_error)?;
    let presentation = materialize_presentation(&base.presentation, presentation_ops, &BUDGET)
        .map_err(engine_error)?;
    let mut interaction = materialize_interactions(&base.interaction, interaction_ops, &BUDGET)
        .map_err(engine_error)?;
    if !interaction_ops.is_empty() {
        keep_withheld_actions(base, &presentation, &mut interaction)?;
    }
    if !presentation_ops.is_empty() {
        use dataviz_semantic_authoring::coherence::{deleted_slicers, prune_slicer_conditions};
        prune_slicer_conditions(
            &mut interaction,
            &deleted_slicers(&base.presentation, &presentation),
        );
        dataviz_semantic_authoring::coherence::prune_deleted_scopes(
            &mut semantic,
            &base.presentation,
            &presentation,
        );
    }
    Ok(CanonicalIr {
        semantic,
        presentation,
        interaction,
    })
}

pub async fn blocking<T, F>(work: F) -> ServiceResult<T>
where
    T: Send + 'static,
    F: FnOnce() -> ServiceResult<T> + Send + 'static,
{
    tokio::task::spawn_blocking(work)
        .await
        .map_err(ServiceError::internal)?
}

#[cfg(test)]
pub(crate) mod tests;
