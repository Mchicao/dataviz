use super::{
    Compiler, InteractionPage, Rule, Spec, cond_json, native_filter_semantics, source_entity,
};
use crate::py::{Fail, Res};
use crate::query::Cond;
use crate::request::Request;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};

pub(super) const SECURED: &str = "the report limits which rows each person can see";
const UNAVAILABLE: &str = "bookmark changes data state";

pub(super) struct SavedAction<'a> {
    pub(super) page: usize,
    pub(super) action_id: String,
    pub(super) visual: String,
    pub(super) opens: String,
    pub(super) filters: &'a [Value],
}

pub(super) fn saved_filters(action: &Value) -> &[Value] {
    action["saved_filters"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default()
}

pub(super) fn is_secured(request: &Request) -> bool {
    request.nodes.iter().any(|node| node.tag == "security_role")
}

pub(super) fn slicer_targets(rules: &[Rule], slicer: &str) -> Vec<String> {
    rules
        .iter()
        .filter(|rule| rule.source == slicer && rule.behavior == "filter")
        .flat_map(|rule| rule.targets.iter().cloned())
        .collect()
}

fn reaches_nothing(rules: &[Rule], specs: &[Spec], slicer: &Spec) -> bool {
    let decided: HashSet<&String> = rules
        .iter()
        .filter(|rule| rule.source == slicer.name)
        .flat_map(|rule| &rule.targets)
        .collect();
    specs
        .iter()
        .filter(|spec| spec.page == slicer.page && spec.name != slicer.name)
        .all(|spec| decided.contains(&spec.name))
}

impl Compiler<'_> {
    fn saved_condition(
        &mut self,
        saved: &Value,
        page: &InteractionPage,
        specs: &[Spec],
    ) -> Res<Option<(usize, Cond)>> {
        let column = &saved["field"]["Column"];
        let (Some(native), Some(entity), Some(property)) = (
            saved["visual"].as_str(),
            source_entity(column.get("Expression")),
            column["Property"].as_str(),
        ) else {
            return Ok(None);
        };
        let visual = format!("{}::{native}", page.page_id);
        let is_slicer = saved["slicer"] == true;
        let Some((place, spec)) = specs.iter().enumerate().find(|(_, spec)| {
            spec.name == visual && !spec.undrawn() && (spec.kind == "slicer") == is_slicer
        }) else {
            return Ok(None);
        };
        let Ok(token) = self.tokens.resolve(entity, property, true) else {
            return Ok(None);
        };
        let card = json!({"field": saved["field"], "filter": saved["filter"]});
        let semantics = match card
            .as_object()
            .map(|card| native_filter_semantics(card, self.tables, self.work))
        {
            Some(Ok(Some(semantics))) => semantics,
            Some(Err(Fail::Py { .. }) | Ok(None)) | None => return Ok(None),
            Some(Err(other)) => return Err(other),
        };
        let Ok([semantics]) = <[_; 1]>::try_from(semantics) else {
            return Ok(None);
        };
        let operator = match semantics.operator {
            "equals" | "in" => "in",
            other @ ("between"
            | "greater_than"
            | "greater_than_or_equals"
            | "less_than"
            | "less_than_or_equals") => other,
            _ => return Ok(None),
        };
        if semantics.clause_target != format!("{entity}.{property}")
            || semantics.clause_target.matches('.').count() != 1
        {
            return Ok(None);
        }
        let targets = if is_slicer {
            let mut fields = spec
                .roles
                .iter()
                .filter(|(_, value)| value.starts_with("field:"));
            let is_filtered = fields.next().is_some_and(|(role, value)| {
                role == "filter_target" && *value == format!("field:{token}")
            });
            let targets = slicer_targets(&page.rules, &visual);
            if !is_filtered
                || fields.next().is_some()
                || targets.is_empty() && !reaches_nothing(&page.rules, specs, spec)
            {
                return Ok(None);
            }
            targets
        } else {
            vec![visual.clone()]
        };
        let condition = Cond {
            filter_id: visual,
            name: property.to_owned(),
            target_field: semantics.clause_target,
            operator: operator.to_owned(),
            values: semantics.values,
            scope: if is_slicer { "page" } else { "visual" },
            target_visual_ids: targets,
            interactive: is_slicer,
            inert: false,
        };
        Ok(Some((place, condition)))
    }

    pub(super) fn apply_saved_filters(
        &mut self,
        pending: Vec<SavedAction<'_>>,
        pages: &mut [InteractionPage],
        specs: &[Spec],
    ) -> Res<()> {
        for action in pending {
            let mut conditions = Vec::with_capacity(action.filters.len());
            if let Some(page) = pages.iter().find(|page| page.page_id == action.opens) {
                for saved in action.filters {
                    match self.saved_condition(saved, page, specs)? {
                        Some(condition) => conditions.push(condition),
                        None => break,
                    }
                }
            }
            let is_complete = conditions.len() == action.filters.len();
            conditions.sort_by_key(|(place, _)| *place);
            let mut added = HashMap::new();
            for (place, condition) in &mut conditions {
                if !condition.interactive {
                    let index = added.entry(*place).or_insert(0usize);
                    condition.filter_id = format!("bookmark:{}:{index}", condition.filter_id);
                    *index += 1;
                }
            }
            let conditions: Vec<Value> = conditions
                .iter()
                .map(|(_, condition)| cond_json(condition))
                .collect();
            let navigations = &mut pages[action.page].navigations;
            if is_complete {
                for navigation in navigations
                    .iter_mut()
                    .filter(|navigation| navigation["action_id"] == *action.action_id)
                {
                    navigation["parameters"]["active_filters"] = json!(conditions);
                }
            } else {
                navigations.retain(|navigation| navigation["action_id"] != *action.action_id);
                self.notes.push(format!(
                    "{}: its action could not be converted ({UNAVAILABLE})",
                    action.visual
                ));
            }
        }
        Ok(())
    }
}
