use super::{Compiler, InteractionPage, PbirBinding, SortKey, Spec, VisualBindings};
use crate::py::{Fail, Res};
use crate::query::{Lookup, sort_by_json};
use serde_json::{Value, json};
use std::collections::HashMap;

pub(super) const UNAVAILABLE: &str = "bookmark sorts by a field that the visual does not show";

type Slot = (String, Option<&'static str>);
type Key = (SortKey, Option<&'static str>);

#[derive(Default)]
pub(super) struct SortSlots {
    slots: Vec<Slot>,
    shown: Vec<Slot>,
}

impl SortSlots {
    pub(super) fn new(bound: &VisualBindings, physical: Option<Vec<PbirBinding>>) -> Self {
        let shown: Vec<Slot> = bound
            .roles
            .iter()
            .map(|(_, reference)| reference.clone())
            .zip(bound.aggregates.iter().copied())
            .collect();
        let slots = match physical {
            Some(pairs) => pairs
                .into_iter()
                .map(
                    |PbirBinding {
                         reference,
                         aggregate,
                         ..
                     }| (reference, aggregate),
                )
                .collect(),
            None => shown.clone(),
        };
        Self { slots, shown }
    }

    fn keys(&self, order: &Value) -> Option<Vec<Key>> {
        let items = order.as_array()?;
        let mut keys: Vec<Key> = Vec::with_capacity(items.len());
        for item in items {
            let direction = match item["direction"].as_str()? {
                "asc" => "asc",
                "desc" => "desc",
                _ => return None,
            };
            if item.get("measure").is_some() {
                return None;
            }
            let index = usize::try_from(item["index"].as_u64()?).ok()?;
            let (reference, aggregate) = self.slots.get(index)?;
            let shown = self
                .shown
                .iter()
                .any(|(name, op)| name == reference && *op == *aggregate);
            let ambiguous = self
                .shown
                .iter()
                .any(|(name, op)| name == reference && *op != *aggregate);
            let repeated = keys.iter().any(|(key, _)| key.reference == *reference);
            if !shown || ambiguous || repeated {
                return None;
            }
            keys.push((
                SortKey {
                    reference: reference.clone(),
                    direction,
                    measure: None,
                },
                *aggregate,
            ));
        }
        (!keys.is_empty()).then_some(keys)
    }
}

pub(super) fn saved_sorts(action: &Value) -> &[Value] {
    action["saved_sorts"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default()
}

pub(super) struct SavedSortAction<'a> {
    pub(super) page: usize,
    pub(super) action_id: String,
    pub(super) visual: String,
    pub(super) opens: String,
    pub(super) sorts: &'a [Value],
}

impl Compiler<'_> {
    pub(super) fn apply_saved_sorts(
        &mut self,
        pending: Vec<SavedSortAction<'_>>,
        pages: &mut [InteractionPage],
        specs: &[Spec],
        slots: &HashMap<String, SortSlots>,
        lookup: &Lookup<'_>,
    ) -> Res<()> {
        for action in pending {
            let mut sorted = Vec::with_capacity(action.sorts.len());
            let mut is_complete = true;
            if let Some(page) = pages.iter().find(|page| page.page_id == action.opens) {
                for saved in action.sorts {
                    self.work.tick()?;
                    let native = saved["visual"].as_str().unwrap_or_default();
                    let name = format!("{}::{native}", page.page_id);
                    let drawn = specs
                        .iter()
                        .any(|spec| spec.name == name && !spec.undrawn());
                    let Some(keys) = drawn
                        .then(|| slots.get(&name))
                        .flatten()
                        .and_then(|slots| slots.keys(&saved["keys"]))
                    else {
                        is_complete = false;
                        break;
                    };
                    let sort_by = match sort_by_json(lookup, &keys, self.work) {
                        Ok(sort_by) => sort_by,
                        Err(Fail::Py { .. }) => {
                            is_complete = false;
                            break;
                        }
                        Err(limit) => return Err(limit),
                    };
                    sorted.push(json!({"visual_id": name, "sort_by": sort_by}));
                }
            } else {
                is_complete = false;
            }
            let navigations = &mut pages[action.page].navigations;
            if is_complete {
                for navigation in navigations
                    .iter_mut()
                    .filter(|navigation| navigation["action_id"] == *action.action_id)
                {
                    navigation["parameters"]["active_sorts"] = json!(sorted);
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
