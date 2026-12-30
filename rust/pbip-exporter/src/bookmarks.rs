use crate::model::{PagePresentation, VisualPresentation};
use crate::pbir::{hex_id, page_id, shown_title, visual_id};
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

fn saved_filters(document: &Value) -> Vec<Value> {
    let filters = document["filterConfig"]["filters"].as_array();
    filters
        .into_iter()
        .flatten()
        .map(|filter| {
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
        })
        .collect()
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
}

impl Bookmark {
    pub(crate) fn read(
        action: &Value,
        slot: usize,
        visual: &VisualPresentation,
        page: &PagePresentation,
        pages: &[PagePresentation],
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
                container["singleVisual"]["objects"] = if found.objects.is_empty() {
                    json!({})
                } else {
                    json!({"merge": found.objects})
                };
                if !found.filters.is_empty() {
                    container["filters"] = json!({"byExpr": found.filters});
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
