use crate::bookmarks::{Bookmark, navigator_group, navigator_objects};
use crate::model::{
    InteractionIR, PageInteractionSpec, PagePresentation, PresentationIR, SemanticModel,
    VisualPresentation, make_approx,
};
use crate::pbir::{
    display_style, font_properties, has_nothing_to_show, image_objects, is_unreadable, page_id,
    picture_resource, shown_title,
};
use dataviz_powerbi_compiler::pbir_format::{
    PAGE_BACKGROUND, VC_VISUAL_LINK, bool_literal, literal_expr, text_literal,
};
use serde_json::{Value, json};
use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};

type PageVisual = (String, String);

fn is_group(visual: &VisualPresentation) -> bool {
    match visual.properties["pbir_visual_type"].as_str() {
        Some(native) => native == "visualGroup",
        None => visual.title == "visualGroup",
    }
}

pub(crate) fn empty_visuals(
    view: &PresentationIR,
    interaction: Option<&InteractionIR>,
) -> (BTreeSet<PageVisual>, Vec<BTreeMap<String, String>>) {
    let sources: BTreeSet<&str> = interaction
        .into_iter()
        .flat_map(|interaction| &interaction.pages)
        .flat_map(|page| &page.navigations)
        .filter_map(|action| action["trigger_source_id"].as_str())
        .collect();
    let mut empty = BTreeSet::new();
    let mut lost = Vec::new();
    for page in &view.pages {
        for visual in &page.visuals {
            let is_empty_group = is_group(visual)
                && visual.intent == "custom_visual"
                && visual.bindings.is_empty()
                && !is_unreadable(visual);
            if !is_empty_group
                && (!has_nothing_to_show(visual) || sources.contains(visual.visual_id.as_str()))
            {
                continue;
            }
            empty.insert((page.page_id.clone(), visual.visual_id.clone()));
            if !is_empty_group {
                lost.push(make_approx(
                    "visual",
                    &visual.visual_id,
                    "this visual has nothing to show in Power BI; not emitted",
                ));
            }
        }
    }
    (empty, lost)
}

pub(crate) fn without_visuals(view: &mut PresentationIR, omitted: &BTreeSet<PageVisual>) {
    for page in &mut view.pages {
        let place = &page.page_id;
        page.visuals
            .retain(|visual| !omitted.contains(&(place.clone(), visual.visual_id.clone())));
    }
}

pub(crate) fn without_actions_of(interaction: &mut InteractionIR, omitted: &BTreeSet<PageVisual>) {
    for page in &mut interaction.pages {
        let place = &page.page_id;
        let is_kept = |id: &String| !omitted.contains(&(place.clone(), id.clone()));
        let keeps_targets = |targets: &mut Vec<String>| {
            let had_targets = !targets.is_empty();
            targets.retain(is_kept);
            !had_targets || !targets.is_empty()
        };
        page.cross_filters.retain_mut(|rule| {
            is_kept(&rule.source_visual_id) && keeps_targets(&mut rule.target_visual_ids)
        });
        page.filters.retain_mut(|filter| {
            keeps_targets(&mut filter.target_visual_ids) || filter.is_interactive_slicer
        });
    }
}

pub(crate) fn tab_orders(visuals: &[VisualPresentation]) -> Vec<i64> {
    let stop = |place: usize| {
        visuals[place].accessibility["tab_index"]
            .as_i64()
            .unwrap_or(0)
    };
    let rank = |place: usize| match stop(place) {
        0 => i64::MAX,
        order => order,
    };
    let compare = |a: f64, b: f64| a.partial_cmp(&b).unwrap_or(Ordering::Equal);
    let mut stops: Vec<usize> = (0..visuals.len())
        .filter(|place| stop(*place) >= 0)
        .collect();
    stops.sort_by(|a, b| {
        let (left, right) = (&visuals[*a].geometry, &visuals[*b].geometry);
        rank(*a)
            .cmp(&rank(*b))
            .then_with(|| compare(left.y, right.y))
            .then_with(|| compare(left.x, right.x))
    });
    let mut orders = vec![-1; visuals.len()];
    for (order, place) in (0..).zip(stops.iter().rev()) {
        orders[*place] = order;
    }
    orders
}

fn link(action: &Value, pages: &[PagePresentation]) -> Option<Value> {
    let kind = action["kind"].as_str().unwrap_or("page_nav");
    let native = match kind {
        "back" => Some("Back"),
        "clear_filters" => Some("ClearAllSlicers"),
        "apply_filters" => Some("ApplyAllSlicers"),
        _ => None,
    };
    if let Some(native) = native {
        return Some(json!({"show": bool_literal(true), "type": text_literal(native)}));
    }
    let changes_view = ["show", "hide", "resets_data"]
        .iter()
        .any(|key| !action["parameters"][*key].is_null());
    if changes_view || !matches!(kind, "page_nav" | "bookmark") {
        return None;
    }
    let target = action["target_page_id"].as_str()?;
    let page = pages.iter().find(|page| page.page_id == target)?;
    Some(json!({
        "show": bool_literal(true),
        "type": text_literal("PageNavigation"),
        "navigationSection": text_literal(&page_id(&page.name)),
    }))
}

pub(crate) fn button_objects(visual: &VisualPresentation, goes_back: bool) -> Value {
    let title = shown_title(visual);
    let icon = if goes_back && title.is_empty() {
        "back"
    } else {
        "blank"
    };
    let mut objects = json!({
        "icon": [{"properties": {"shapeType": text_literal(icon)}, "selector": {"id": "default"}}],
        "outline": [{"properties": {"show": bool_literal(false)}}],
    });
    if !title.is_empty() {
        let mut label = font_properties(display_style(visual));
        label.insert("text".to_owned(), text_literal(title));
        objects["text"] = json!([
            {"properties": {"show": bool_literal(true)}},
            {"properties": label, "selector": {"id": "default"}},
        ]);
    }
    objects
}

pub(crate) struct Actions<'a> {
    page: &'a PagePresentation,
    pages: &'a [PagePresentation],
    model: &'a SemanticModel,
    navigations: &'a [Value],
    linked: BTreeSet<usize>,
    pub(crate) bookmarks: Vec<Bookmark>,
}

impl<'a> Actions<'a> {
    pub(crate) fn new(
        interaction: Option<&'a PageInteractionSpec>,
        page: &'a PagePresentation,
        pages: &'a [PagePresentation],
        model: &'a SemanticModel,
    ) -> Self {
        Self {
            page,
            pages,
            model,
            navigations: interaction.map_or(&[], |page| page.navigations.as_slice()),
            linked: BTreeSet::new(),
            bookmarks: Vec::new(),
        }
    }

    fn read(&self, action: &Value, slot: usize, visual: &VisualPresentation) -> Option<Bookmark> {
        Bookmark::read(action, slot, visual, self.page, self.pages, self.model)
    }

    fn export_navigator(
        &mut self,
        document: &mut Value,
        visual: &VisualPresentation,
        actions: &[(usize, &Value)],
    ) {
        let group = navigator_group(self.page, visual);
        let listed = self.bookmarks.len();
        for (slot, action) in actions {
            if let Some(bookmark) = self.read(action, *slot, visual) {
                self.bookmarks.push(bookmark.listed_in(&group));
                self.linked.insert(*slot);
            }
        }
        if self.bookmarks.len() > listed {
            document["visual"]["visualType"] = json!("bookmarkNavigator");
            document["visual"]["objects"] = navigator_objects(visual, Some(&group));
        }
    }

    pub(crate) fn export(&mut self, document: &mut Value, visual: &VisualPresentation) {
        let actions: Vec<(usize, &Value)> = self
            .navigations
            .iter()
            .enumerate()
            .filter(|(_, action)| action["trigger_source_id"] == visual.visual_id.as_str())
            .collect();
        if visual.properties["pbir_visual_type"] == "bookmarkNavigator"
            && visual.bindings.is_empty()
        {
            self.export_navigator(document, visual, &actions);
            return;
        }
        let [(slot, action)] = actions[..] else {
            return;
        };
        let page_link = link(action, self.pages);
        let bookmark = match page_link {
            Some(_) => None,
            None => self.read(action, slot, visual),
        };
        let Some(link) = page_link.or_else(|| bookmark.as_ref().map(Bookmark::link)) else {
            return;
        };
        let body = &mut document["visual"];
        match body["visualType"].as_str() {
            Some("textbox" | "actionButton")
                if visual.bindings.is_empty()
                    && matches!(visual.intent.as_str(), "custom_visual" | "text_box") =>
            {
                body["visualType"] = json!("actionButton");
                body["objects"] = button_objects(visual, action["kind"] == "back");
            }
            Some("image" | "shape") if body["visualContainerObjects"][VC_VISUAL_LINK].is_null() => {
            }
            _ => return,
        }
        body["visualContainerObjects"][VC_VISUAL_LINK] = json!([{"properties": link}]);
        self.linked.insert(slot);
        self.bookmarks.extend(bookmark);
    }

    pub(crate) fn unexported(&self) -> impl Iterator<Item = &'static str> {
        self.navigations
            .iter()
            .enumerate()
            .filter(|(slot, _)| !self.linked.contains(slot))
            .map(|(_, action)| match action["kind"].as_str() {
                Some("bookmark") => "interaction_bookmark",
                Some("clear_filters" | "apply_filters") => "interaction_slicer_button",
                _ => "interaction_navigation",
            })
    }
}

fn first_properties(entries: &mut Value) -> &mut Value {
    if entries.is_null() {
        *entries = json!([{"properties": {}}]);
    }
    &mut entries[0]["properties"]
}

pub(crate) fn add_page_picture(document: &mut Value, page: &PagePresentation) {
    let picture = &page.properties["image"];
    let Some(name) = picture_resource(picture) else {
        return;
    };
    let objects = image_objects(&name, picture["fit"].as_str().unwrap_or(""));
    let opacity = picture["opacity"].as_f64().unwrap_or(1.0).clamp(0.0, 1.0);
    let properties = first_properties(&mut document["objects"][PAGE_BACKGROUND]);
    properties["image"] = json!({"image": {
        "name": text_literal(&name),
        "url": objects["general"][0]["properties"]["imageUrl"],
        "scaling": objects["imageScaling"][0]["properties"]["imageScalingType"],
    }});
    properties["transparency"] = literal_expr(&format!("{}D", ((1.0 - opacity) * 100.0).round()));
}
