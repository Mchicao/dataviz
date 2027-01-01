use super::{NULL, Node, Request, Res, Work, is_secured, saved_filters};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap, HashSet};

const AMBIGUOUS: &str = "bookmark result depends on earlier bookmarks";

pub(super) type Trigger = (usize, usize);
type Flags<'a> = HashMap<&'a str, bool>;
type Changes = Result<BTreeMap<String, bool>, &'static str>;

#[derive(Default)]
pub(super) struct Toggles {
    actions: HashMap<Trigger, Changes>,
    changing: HashSet<String>,
    revealed: HashSet<String>,
}

pub(super) fn is_hidden(visual: &Value) -> bool {
    visual["pbix_hidden"] == true || visual["isHidden"] == true
}

pub(super) fn is_hidden_page(page: &Node) -> bool {
    page.raw
        .as_ref()
        .is_some_and(|raw| raw["visibility"] == "HiddenInViewMode")
}

pub(super) fn authored_hidden(visual: &Value, siblings: &HashMap<&str, &Value>) -> bool {
    chain("", visual, siblings).any(|(_, visual)| is_hidden(visual))
}

pub(super) fn chain<'a>(
    id: &'a str,
    visual: &'a Value,
    siblings: &'a HashMap<&'a str, &'a Value>,
) -> impl Iterator<Item = (&'a str, &'a Value)> {
    std::iter::successors(Some((id, visual)), move |&(_, current)| {
        let parent = current["parentGroupName"].as_str()?;
        Some((parent, *siblings.get(parent)?))
    })
    .take(siblings.len() + 1)
}

pub(super) fn actions(raw: &Value) -> impl Iterator<Item = (usize, &Value)> {
    std::iter::once(&raw["pbix_action"])
        .chain(raw["pbix_navigator"].as_array().into_iter().flatten())
        .enumerate()
        .filter(|(_, action)| action.is_object())
}

fn flags(action: &Value) -> Flags<'_> {
    [("shown", false), ("hidden", true)]
        .into_iter()
        .flat_map(|(key, hidden)| {
            action["visibility"][key]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(move |name| (name, hidden))
        })
        .collect()
}

pub(super) fn page_id(page: &Node) -> &str {
    if page.page_id.is_empty() {
        &page.name
    } else {
        &page.page_id
    }
}

pub(super) fn toggles(request: &Request, pages: &[usize], work: &mut Work) -> Res<Toggles> {
    let mut layouts: HashMap<&str, HashMap<&str, &Value>> = HashMap::new();
    let mut groups: HashSet<(&str, &str)> = HashSet::new();
    let mut requests: Vec<(Trigger, &str, Flags<'_>)> = Vec::new();
    let is_secured = is_secured(request);
    for page in pages.iter().map(|index| &request.nodes[*index]) {
        let id = page_id(page);
        let layout = layouts.entry(id).or_default();
        for index in &page.kids {
            let visual = &request.nodes[*index];
            if visual.kind != "visual" {
                continue;
            }
            let raw = visual.raw.as_ref().unwrap_or(&NULL);
            layout.insert(visual.visual_id.as_str(), raw);
            if visual.visual_type == "visualGroup" {
                groups.insert((id, visual.visual_id.as_str()));
            }
            for (slot, action) in actions(raw) {
                if action["kind"] != "bookmark"
                    || !action["reason"].is_null()
                    || is_secured && !saved_filters(action).is_empty()
                {
                    continue;
                }
                let flags = flags(action);
                if !flags.is_empty() {
                    let opened = action["target_page"].as_str().unwrap_or(id);
                    requests.push(((*index, slot), opened, flags));
                }
            }
        }
    }
    let mut varying: HashSet<(&str, &str)> = HashSet::new();
    for (_, page, flags) in &requests {
        let Some(layout) = layouts.get(page) else {
            continue;
        };
        for (name, hidden) in flags {
            if layout
                .get(name)
                .is_some_and(|visual| is_hidden(visual) != *hidden)
            {
                varying.insert((*page, *name));
            }
        }
    }
    let mut out = Toggles::default();
    for (index, page, flags) in &requests {
        let Some(layout) = layouts.get(page) else {
            continue;
        };
        let mut changes = Ok(BTreeMap::new());
        for (native, visual) in layout {
            work.tick()?;
            if groups.contains(&(*page, *native)) {
                continue;
            }
            let mut known = false;
            let mut hidden = false;
            let mut fixed_hidden = false;
            let mut open = false;
            for (name, item) in chain(native, visual, layout) {
                if let Some(flag) = flags.get(name) {
                    known = true;
                    hidden |= flag;
                } else if varying.contains(&(*page, name)) {
                    open = true;
                } else {
                    fixed_hidden |= is_hidden(item);
                }
            }
            if !known {
                continue;
            }
            if !hidden && !fixed_hidden && open {
                changes = Err(AMBIGUOUS);
                break;
            }
            if let Ok(changes) = &mut changes {
                changes.insert(format!("{page}::{native}"), hidden || fixed_hidden);
            }
        }
        if let Ok(changes) = &changes {
            for (native, visual) in layout {
                let name = format!("{page}::{native}");
                let Some(hidden) = changes.get(&name) else {
                    continue;
                };
                let authored = authored_hidden(visual, layout);
                if *hidden != authored {
                    if authored {
                        out.revealed.insert(name.clone());
                    }
                    out.changing.insert(name);
                }
            }
        }
        out.actions.insert(*index, changes);
    }
    Ok(out)
}

impl Toggles {
    pub(super) fn reveals(&self, visual: &str) -> bool {
        self.revealed.contains(visual)
    }

    pub(super) fn parameters(&self, trigger: Trigger) -> Result<Value, &'static str> {
        let changes = match self.actions.get(&trigger) {
            Some(Ok(changes)) => changes,
            Some(Err(reason)) => return Err(*reason),
            None => return Ok(json!({})),
        };
        let names = |hidden: bool| -> Vec<&String> {
            changes
                .iter()
                .filter(|(name, value)| **value == hidden && self.changing.contains(*name))
                .map(|(name, _)| name)
                .collect()
        };
        let (show, hide) = (names(false), names(true));
        Ok(if show.is_empty() && hide.is_empty() {
            json!({})
        } else {
            json!({"show": show, "hide": hide})
        })
    }
}
