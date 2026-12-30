use crate::adapter::{condition_filter, interaction_filter_target};
use crate::model::{FilterCondition, PagePresentation, SemanticModel, VisualPresentation};
use crate::pbir::{hex_id, is_unreadable, page_id, shown_title, visual_id, visual_type_mapping};
use dataviz_powerbi_compiler::pbir_format::{bool_literal, literal_expr, text_literal};
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, BTreeSet};

const SCHEMA_BOOKMARK: &str = "https://developer.microsoft.com/json-schemas/fabric/item/report/definition/bookmark/2.1.0/schema.json";
const SCHEMA_BOOKMARKS: &str = "https://developer.microsoft.com/json-schemas/fabric/item/report/definition/bookmarksMetadata/1.0.0/schema.json";
const ADDED_BY_USER: u8 = 1;

struct SavedVisual {
    id: String,
    kind: Value,
    filters: Vec<Value>,
    objects: Map<String, Value>,
    is_hidden: bool,
}

pub(crate) struct SavedPage {
    filters: Vec<Value>,
    visuals: BTreeMap<String, SavedVisual>,
}

fn saved_filter(filter: &Value) -> Value {
    let mut saved = json!({
        "name": filter["name"],
        "type": filter["type"],
        "expression": filter["field"],
        "howCreated": ADDED_BY_USER,
    });
    if filter["filter"].is_object() {
        saved["filter"] = filter["filter"].clone();
    }
    saved
}

fn saved_filters(document: &Value) -> Vec<Value> {
    let filters = document["filterConfig"]["filters"].as_array();
    filters.into_iter().flatten().map(saved_filter).collect()
}

impl SavedPage {
    pub(crate) fn new(document: &Value) -> Self {
        Self {
            filters: saved_filters(document),
            visuals: BTreeMap::new(),
        }
    }

    pub(crate) fn add(&mut self, source: &str, id: &str, document: &Value) {
        let body = &document["visual"];
        let is_slicer = body["visualType"]
            .as_str()
            .is_some_and(|kind| kind.to_lowercase().contains("slicer"));
        let mut objects = Map::new();
        for card in ["general", "data"] {
            if is_slicer && let Some(entries) = body["objects"].get(card) {
                objects.insert(card.to_owned(), entries.clone());
            }
        }
        let visual = SavedVisual {
            id: id.to_owned(),
            kind: body["visualType"].clone(),
            filters: saved_filters(document),
            objects,
            is_hidden: document["isHidden"] == true,
        };
        self.visuals.insert(source.to_owned(), visual);
    }
}

struct ChosenFilter {
    visual: String,
    is_slicer: bool,
    native: Value,
}

fn writes_slicer(visual: &VisualPresentation, field: &Value, model: &SemanticModel) -> bool {
    let is_native = matches!(
        visual_type_mapping(visual, &[]),
        Some(("slicer" | "advancedSlicerVisual", _))
    );
    let [binding] = visual.bindings.as_slice() else {
        return false;
    };
    let column = &field["Column"];
    is_native
        && interaction_filter_target(model, &binding.field_name).is_some_and(
            |(kind, entity, name)| {
                kind == "column"
                    && column["Property"] == name.as_str()
                    && column["Expression"]["SourceRef"]["Entity"] == entity.as_str()
            },
        )
}

fn chosen_filters(
    parameters: &Value,
    page: &PagePresentation,
    model: &SemanticModel,
) -> Option<Vec<ChosenFilter>> {
    let mut chosen = Vec::new();
    let filters = match &parameters["active_filters"] {
        Value::Null => return Some(chosen),
        filters => filters.as_array()?,
    };
    for filter in filters {
        let condition: FilterCondition = serde_json::from_value(filter.clone()).ok()?;
        let is_slicer = condition.is_interactive_slicer;
        let owners = if is_slicer {
            std::slice::from_ref(&condition.filter_id)
        } else {
            condition.target_visual_ids.as_slice()
        };
        if owners.is_empty() {
            return None;
        }
        for owner in owners {
            let visual = page
                .visuals
                .iter()
                .find(|visual| visual.visual_id == *owner && !is_unreadable(visual))?;
            let key = format!("bookmark:{}:{owner}", condition.filter_id);
            let mut losses = Vec::new();
            let native = condition_filter(&key, model, &condition, &mut losses)?;
            let [clause] = native["filter"]["Where"].as_array()?.as_slice() else {
                return None;
            };
            let is_plain = ["In", "Comparison"]
                .iter()
                .any(|kind| clause["Condition"][*kind].is_object());
            let is_kept = if is_slicer {
                writes_slicer(visual, &native["field"], model)
            } else {
                !visual.bindings.is_empty() && !visual.intent.contains("slicer")
            };
            if !losses.is_empty() || !is_plain || !is_kept || !native["field"]["Column"].is_object()
            {
                return None;
            }
            chosen.push(ChosenFilter {
                visual: owner.clone(),
                is_slicer,
                native,
            });
        }
    }
    Some(chosen)
}

fn choose(general: &mut Value, filter: &Value) {
    if !general.is_array() {
        *general = json!([]);
    }
    let Some(entries) = general.as_array_mut() else {
        return;
    };
    for entry in entries.iter_mut() {
        if let Some(properties) = entry["properties"].as_object_mut() {
            properties.shift_remove("filter");
        }
    }
    entries.retain(|entry| {
        entry["properties"]
            .as_object()
            .is_none_or(|item| !item.is_empty())
    });
    let place = entries
        .iter()
        .position(|entry| entry.get("selector").is_none() && entry["properties"].is_object());
    let place = place.unwrap_or_else(|| {
        entries.insert(0, json!({"properties": {}}));
        0
    });
    entries[place]["properties"]["filter"] = json!({"filter": filter});
}

pub(crate) struct Bookmark {
    name: String,
    label: String,
    navigator: Option<String>,
    place: usize,
    opens_page: bool,
    shown: BTreeSet<String>,
    hidden: BTreeSet<String>,
    resets_data: bool,
    reset_visuals: Option<BTreeSet<String>>,
    chosen: Vec<ChosenFilter>,
}

impl Bookmark {
    pub(crate) fn read(
        action: &Value,
        slot: usize,
        visual: &VisualPresentation,
        page: &PagePresentation,
        pages: &[PagePresentation],
        model: &SemanticModel,
    ) -> Option<Self> {
        if action["kind"] != "bookmark" {
            return None;
        }
        let target = action["target_page_id"]
            .as_str()
            .filter(|id| !id.is_empty());
        let opened = target.unwrap_or(&page.page_id);
        let place = pages.iter().position(|page| page.page_id == opened)?;
        let visuals = &pages[place].visuals;
        let parameters = &action["parameters"];
        let read = |key: &str| {
            let names = parameters[key].as_array()?;
            let ids = visuals.iter().map(|visual| &visual.visual_id);
            let found = ids.filter(|id| names.iter().any(|name| name == id.as_str()));
            Some(found.cloned().collect::<BTreeSet<String>>())
        };
        let shown = read("show").unwrap_or_default();
        let hidden = read("hide").unwrap_or_default();
        let reset_visuals = read("reset_visuals");
        let resets_data = parameters["resets_data"] == true
            && reset_visuals.as_ref().is_none_or(|names| !names.is_empty());
        if target.is_none() && shown.is_empty() && hidden.is_empty() && !resets_data {
            return None;
        }
        if resets_data && let Some(names) = &reset_visuals {
            let keeps_data = |visual: &VisualPresentation| {
                let id = &visual.visual_id;
                let changes = shown.contains(id) || hidden.contains(id);
                changes && !names.contains(id) && !visual.bindings.is_empty()
            };
            if visuals.iter().any(keeps_data) {
                return None;
            }
        }
        let chosen = chosen_filters(parameters, &pages[place], model)?;
        let is_reset = |filter: &ChosenFilter| {
            resets_data
                && reset_visuals
                    .as_ref()
                    .is_none_or(|names| names.contains(&filter.visual))
        };
        if !chosen.iter().all(is_reset) {
            return None;
        }
        let label = [
            parameters["label"].as_str().unwrap_or(""),
            shown_title(visual),
        ]
        .into_iter()
        .map(str::trim)
        .find(|text| !text.is_empty())
        .unwrap_or("Bookmark");
        let parts = ["bookmark", &page.name, &visual.visual_id, &slot.to_string()];
        Some(Self {
            name: hex_id(&parts, 20),
            label: label.to_owned(),
            navigator: None,
            place,
            opens_page: target.is_some(),
            shown,
            hidden,
            resets_data,
            reset_visuals,
            chosen,
        })
    }

    pub(crate) fn link(&self) -> Value {
        json!({
            "show": bool_literal(true),
            "type": text_literal("Bookmark"),
            "bookmark": text_literal(&self.name),
        })
    }

    pub(crate) fn listed_in(mut self, navigator: &str) -> Self {
        self.navigator = Some(navigator.to_owned());
        self
    }

    fn resets(&self, id: &str) -> bool {
        let names = self.reset_visuals.as_ref();
        self.resets_data && names.is_none_or(|names| names.contains(id))
    }

    fn document(&self, pages: &[PagePresentation], saved: &[SavedPage], report: &Value) -> Value {
        let (page, state) = (&pages[self.place], &saved[self.place]);
        let changes_view = !self.shown.is_empty() || !self.hidden.is_empty();
        let resets_page = self.resets_data && self.reset_visuals.is_none();
        let mut targets = Vec::new();
        let mut containers = Map::new();
        for visual in &page.visuals {
            let id = &visual.visual_id;
            let (is_shown, is_hidden) = (self.shown.contains(id), self.hidden.contains(id));
            let resets = self.resets(id);
            let Some(found) = state.visuals.get(id) else {
                continue;
            };
            if !is_shown && !is_hidden && !resets {
                continue;
            }
            let mut container = json!({"singleVisual": {"visualType": found.kind}});
            if resets {
                let mut objects = found.objects.clone();
                let mut filters = found.filters.clone();
                for chosen in self.chosen.iter().filter(|chosen| chosen.visual == *id) {
                    if chosen.is_slicer {
                        let general = objects.entry("general").or_insert(Value::Null);
                        choose(general, &chosen.native["filter"]);
                    } else {
                        filters.push(saved_filter(&chosen.native));
                    }
                }
                container["singleVisual"]["objects"] = if objects.is_empty() {
                    json!({})
                } else {
                    json!({"merge": objects})
                };
                if !filters.is_empty() {
                    container["filters"] = json!({"byExpr": filters});
                }
            }
            if is_hidden || (changes_view && !is_shown && found.is_hidden) {
                container["singleVisual"]["display"] = json!({"mode": "hidden"});
            }
            containers.insert(found.id.clone(), container);
            targets.push(found.id.as_str());
        }
        let section_id = page_id(&page.name);
        let mut section = json!({"visualContainers": containers});
        let mut exploration = json!({"version": "1.3", "activeSection": section_id});
        let mut options = json!({});
        if resets_page {
            if !state.filters.is_empty() {
                section["filters"] = json!({"byExpr": state.filters});
            }
            let shared = saved_filters(report);
            if !shared.is_empty() {
                exploration["filters"] = json!({"byExpr": shared});
            }
        } else {
            if !targets.is_empty() {
                options["applyOnlyToTargetVisuals"] = json!(true);
            }
            options["targetVisualNames"] = json!(targets);
        }
        exploration["sections"] = json!({});
        exploration["sections"][section_id] = section;
        for (key, is_suppressed) in [
            ("suppressActiveSection", !self.opens_page),
            ("suppressData", !self.resets_data),
            ("suppressDisplay", !changes_view),
        ] {
            if is_suppressed {
                options[key] = json!(true);
            }
        }
        json!({
            "$schema": SCHEMA_BOOKMARK,
            "displayName": self.label,
            "name": self.name,
            "options": options,
            "explorationState": exploration,
        })
    }
}

pub(crate) fn navigator_objects(visual: &VisualPresentation, group: Option<&str>) -> Value {
    let is_vertical = visual.geometry.height > visual.geometry.width;
    let orientation = literal_expr(if is_vertical { "1D" } else { "0D" });
    let mut objects = json!({"layout": [{"properties": {"orientation": orientation}}]});
    if let Some(group) = group {
        objects["bookmarks"] = json!([{"properties": {"bookmarkGroup": text_literal(group)}}]);
    }
    objects
}

pub(crate) fn navigator_group(page: &PagePresentation, visual: &VisualPresentation) -> String {
    let id = visual_id(&page.name, &visual.visual_id);
    hex_id(&["bookmark_group", &id], 20)
}

pub(crate) fn bookmark_documents(
    bookmarks: &[Bookmark],
    pages: &[PagePresentation],
    saved: &[SavedPage],
    report: &Value,
) -> Vec<(String, Value)> {
    let mut items: Vec<Value> = Vec::new();
    let mut documents = Vec::new();
    for bookmark in bookmarks {
        documents.push((
            format!("{}.bookmark.json", bookmark.name),
            bookmark.document(pages, saved, report),
        ));
        let Some(group) = &bookmark.navigator else {
            items.push(json!({"name": bookmark.name}));
            continue;
        };
        let child = json!(bookmark.name);
        match items.last_mut() {
            Some(item) if item["name"] == group.as_str() => {
                if let Some(children) = item["children"].as_array_mut() {
                    children.push(child);
                }
            }
            _ => items.push(json!({
                "name": group,
                "displayName": "Bookmarks",
                "children": [child],
            })),
        }
    }
    if !items.is_empty() {
        documents.push((
            "bookmarks.json".to_owned(),
            json!({"$schema": SCHEMA_BOOKMARKS, "items": items}),
        ));
    }
    documents
}
