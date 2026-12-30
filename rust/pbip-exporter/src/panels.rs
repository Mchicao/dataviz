use crate::adapter::visual_scope_matches;
use crate::along::{Metrics, reads_along};
use crate::kept_rows::HIDDEN_ROWS;
use crate::model::{
    DataBinding, InteractionIR, PagePresentation, PresentationIR, SemanticModel,
    VisualPresentation, casefold_str,
};
use crate::pbir::{has_hidden_title, is_unreadable, role_family};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashSet};

pub(crate) const EVERY_CATEGORY: &str = "every_category";
const TITLE_HEIGHT: f64 = 26.0;

type Measure = (String, Option<String>);

pub(crate) struct Split {
    page_id: String,
    source: String,
    added: Vec<String>,
}

pub(crate) fn is_from_tableau(view: &PresentationIR) -> bool {
    view.metadata["origin"] == "tableau"
}

pub(crate) fn source_role<'a>(visual: &VisualPresentation, binding: &'a DataBinding) -> &'a str {
    binding
        .binding_id
        .strip_prefix(visual.visual_id.as_str())
        .and_then(|rest| rest.strip_prefix("::"))
        .and_then(|rest| rest.rsplit_once('_'))
        .map_or("", |(role, _)| role)
}

pub(crate) fn is_measure(binding: &DataBinding, metrics: &HashSet<&str>) -> bool {
    binding
        .aggregation
        .as_deref()
        .is_some_and(|s| !s.is_empty())
        || metrics.contains(binding.field_name.as_str())
}

fn measure(binding: &DataBinding) -> Measure {
    (binding.field_name.clone(), binding.aggregation.clone())
}

fn value_family(visual: &VisualPresentation, metrics: &HashSet<&str>) -> &'static str {
    let has_vertical = visual
        .bindings
        .iter()
        .any(|binding| role_family(&binding.role) == "y_axis" && is_measure(binding, metrics));
    if visual.intent == "bar" && !has_vertical {
        "x_axis"
    } else {
        "y_axis"
    }
}

fn axis_groups(visual: &VisualPresentation, metrics: &HashSet<&str>) -> Vec<Vec<Measure>> {
    if is_unreadable(visual)
        || !matches!(visual.intent.as_str(), "area" | "bar" | "column" | "line")
    {
        return Vec::new();
    }
    let family = value_family(visual, metrics);
    let mut groups: Vec<(bool, Vec<Measure>)> = Vec::new();
    for binding in &visual.bindings {
        let shown = measure(binding);
        if role_family(&binding.role) != family
            || !is_measure(binding, metrics)
            || groups.iter().any(|(_, known)| known.contains(&shown))
        {
            continue;
        }
        let role = source_role(visual, binding);
        let is_shared = visual.properties["shared_axis"]
            .as_array()
            .is_some_and(|roles| roles.iter().any(|shared| shared == role));
        match groups.iter_mut().find(|(known, _)| is_shared && *known) {
            Some((_, measures)) => measures.push(shown),
            None => groups.push((is_shared, vec![shown])),
        }
    }
    if groups.len() < 2 {
        return Vec::new();
    }
    groups.into_iter().map(|(_, measures)| measures).collect()
}

pub(crate) fn metric_names(model: &SemanticModel) -> HashSet<&str> {
    model.metrics.iter().map(|m| m.name.as_str()).collect()
}

pub(crate) fn has_panels(view: &PresentationIR, model: &SemanticModel) -> bool {
    let metrics = metric_names(model);
    is_from_tableau(view)
        && view
            .pages
            .iter()
            .flat_map(|page| &page.visuals)
            .any(|visual| !axis_groups(visual, &metrics).is_empty())
}

fn has_line(visual: &VisualPresentation) -> bool {
    visual.properties["reference_lines"].is_array()
}

pub(crate) fn has_lines(view: &PresentationIR) -> bool {
    is_from_tableau(view)
        && view
            .pages
            .iter()
            .any(|page| page.visuals.iter().any(has_line))
}

pub(crate) fn place_lines(view: &mut PresentationIR) {
    for visual in view.pages.iter_mut().flat_map(|page| &mut page.visuals) {
        let bindings = &visual.bindings;
        let Some(lines) = visual
            .properties
            .get_mut("reference_lines")
            .and_then(Value::as_array_mut)
        else {
            continue;
        };
        for line in lines {
            let drawn = line["axis_measure"]
                .as_str()
                .and_then(|name| name.strip_prefix("measure:"))
                .and_then(|name| {
                    bindings.iter().find(|binding| {
                        binding.field_name == name
                            && matches!(role_family(&binding.role), "x_axis" | "y_axis")
                    })
                });
            if let Some(binding) = drawn {
                line["axis_role"] = json!(binding.role);
            }
        }
    }
}

fn keep_lines(panel: &mut VisualPresentation, roles: &[String], is_first: bool) {
    if let Some(lines) = panel
        .properties
        .get_mut("reference_lines")
        .and_then(Value::as_array_mut)
    {
        lines.retain(|line| {
            line["axis_role"]
                .as_str()
                .map_or(is_first, |role| roles.iter().any(|own| own == role))
        });
    }
}

fn place(panel: &mut VisualPresentation, index: usize, count: usize, is_across: bool) {
    let is_first = index == 0;
    let has_title = !panel.title.is_empty()
        && !has_hidden_title(panel)
        && panel.geometry.height > 2.0 * TITLE_HEIGHT;
    let title = if has_title { TITLE_HEIGHT } else { 0.0 };
    let (parts, before) = (count as f64, index as f64);
    let shown = &mut panel.geometry;
    if is_across {
        shown.width /= parts;
        shown.x += shown.width * before;
        if !is_first {
            shown.height -= title;
        }
    } else {
        let share = (shown.height - title) / parts;
        shown.height = if is_first { share + title } else { share };
        shown.y += share * before;
    }
    if !is_first {
        shown.y += title;
    }
    if let [top, right, bottom, left] = shown.padding.as_mut_slice() {
        let (start, end) = if is_across {
            (left, right)
        } else {
            (top, bottom)
        };
        if !is_first {
            *start = 0.0;
        }
        if index + 1 < count {
            *end = 0.0;
        }
    }
}

fn paint_axis(panel: &mut VisualPresentation, index: usize, named: Option<String>) {
    if index > 0 {
        let axes = &panel.properties["axes"];
        let second = &axes["second"]["reversed"];
        let reversed = if second.is_null() {
            &axes["value"]["reversed"]
        } else {
            second
        };
        let value = if reversed.is_null() {
            json!({})
        } else {
            json!({"reversed": reversed})
        };
        panel.properties["axes"]["value"] = value;
    }
    if let Some(axes) = panel.properties["axes"].as_object_mut() {
        axes.remove("second");
    }
    let value = &panel.properties["axes"]["value"];
    if let Some(name) = named
        && value["show_title"].is_null()
        && value["title"].is_null()
    {
        panel.properties["axes"]["value"]["title"] = json!(name);
    }
}

fn panel(
    source: &VisualPresentation,
    metrics: &HashSet<&str>,
    groups: &[Vec<Measure>],
    index: usize,
    id: &str,
) -> VisualPresentation {
    let family = value_family(source, metrics);
    let own = &groups[index];
    let mut panel = source.clone();
    if !panel.properties.is_object() {
        panel.properties = json!({});
    }
    place(&mut panel, index, groups.len(), family == "x_axis");
    let shown = source
        .bindings
        .iter()
        .find(|binding| role_family(&binding.role) == family && own.contains(&measure(binding)));
    let marks = &source.properties["panel_marks"];
    if let Some(mark) = shown.and_then(|binding| marks[source_role(source, binding)].as_str()) {
        mark.clone_into(&mut panel.intent);
    }
    let named = shown.filter(|_| own.len() == 1).map(|binding| {
        let name = binding.display_name.as_ref().filter(|s| !s.is_empty());
        name.unwrap_or(&binding.field_name).clone()
    });
    paint_axis(&mut panel, index, named);
    let roles: Vec<String> = source
        .bindings
        .iter()
        .filter(|binding| role_family(&binding.role) == family && own.contains(&measure(binding)))
        .map(|binding| binding.role.clone())
        .collect();
    keep_lines(&mut panel, &roles, index == 0);
    let is_foreign = |binding: &DataBinding| {
        let shown = measure(binding);
        [family, "label"].contains(&role_family(&binding.role))
            && !own.contains(&shown)
            && groups.iter().any(|group| group.contains(&shown))
    };
    panel.bindings.retain_mut(|binding| {
        if !is_foreign(binding) {
            return true;
        }
        "tooltip".clone_into(&mut binding.role);
        binding.sort_order.is_some()
    });
    if let [role] = roles.as_slice() {
        for binding in &mut panel.bindings {
            if binding.role == *role {
                family.clone_into(&mut binding.role);
            }
        }
    }
    if index == 0 {
        return panel;
    }
    for binding in &mut panel.bindings {
        if let Some(rest) = binding.binding_id.strip_prefix(source.visual_id.as_str()) {
            binding.binding_id = format!("{id}{rest}");
        }
    }
    id.clone_into(&mut panel.visual_id);
    panel.subtitle.clear();
    panel.properties["display_style"]["show_title"] = json!(false);
    panel
}

fn split_page(
    page: &mut PagePresentation,
    metrics: &HashSet<&str>,
    calculated: &HashSet<&str>,
    taken: &mut HashSet<String>,
) -> Vec<Split> {
    let mut splits = Vec::new();
    let mut visuals = Vec::with_capacity(page.visuals.len());
    for visual in page.visuals.drain(..) {
        let groups = axis_groups(&visual, metrics);
        if groups.is_empty() {
            visuals.push(visual);
            continue;
        }
        let can_be_blank = visual.properties[HIDDEN_ROWS] != true
            && groups
                .iter()
                .flatten()
                .any(|(name, _)| calculated.contains(name.as_str()));
        let mut added = Vec::new();
        for index in 0..groups.len() {
            let mut id = visual.visual_id.clone();
            if index > 0 {
                id = format!("{id}::panel_{}", index + 1);
                while !taken.insert(casefold_str(&id)) {
                    id.push('_');
                }
                added.push(id.clone());
            }
            let mut panel = panel(&visual, metrics, &groups, index, &id);
            if can_be_blank {
                panel.properties[EVERY_CATEGORY] = json!(true);
            }
            visuals.push(panel);
        }
        splits.push(Split {
            page_id: page.page_id.clone(),
            source: visual.visual_id,
            added,
        });
    }
    page.visuals = visuals;
    splits
}

pub(crate) fn split_panels(view: &mut PresentationIR, model: &mut SemanticModel) -> Vec<Split> {
    let metrics = metric_names(model);
    let known: Metrics = model.metrics.iter().map(|m| (m.name.as_str(), m)).collect();
    let calculated: HashSet<&str> = model
        .metrics
        .iter()
        .filter(|metric| reads_along(metric, &known))
        .map(|metric| metric.name.as_str())
        .collect();
    let mut taken: HashSet<String> = view
        .pages
        .iter()
        .flat_map(|page| &page.visuals)
        .map(|visual| casefold_str(&visual.visual_id))
        .collect();
    let splits: Vec<Split> = view
        .pages
        .iter_mut()
        .flat_map(|page| split_page(page, &metrics, &calculated, &mut taken))
        .collect();
    for filter in &mut model.filters {
        for split in &splits {
            let mut scopes = filter.applies_to.iter();
            if scopes.any(|scope| visual_scope_matches(scope.trim(), &split.source)) {
                let added = split.added.iter().map(|id| format!("visual:{id}"));
                filter.applies_to.extend(added);
            }
        }
    }
    splits
}

fn add_ids(ids: &mut Vec<String>, split: &Split) {
    if ids.contains(&split.source) {
        ids.extend(split.added.iter().cloned());
    }
}

fn follow_navigation(action: &mut Value, split: &Split) {
    for key in ["show", "hide", "reset_visuals"] {
        let Some(ids) = action
            .get_mut("parameters")
            .and_then(|parameters| parameters.get_mut(key))
            .and_then(Value::as_array_mut)
        else {
            continue;
        };
        if ids.iter().any(|id| id == split.source.as_str()) {
            ids.extend(split.added.iter().map(|id| json!(id)));
        }
    }
    let filters = action
        .get_mut("parameters")
        .and_then(|parameters| parameters.get_mut("active_filters"))
        .and_then(Value::as_array_mut);
    for filter in filters.into_iter().flatten() {
        if let Some(ids) = filter
            .get_mut("target_visual_ids")
            .and_then(Value::as_array_mut)
            && ids.iter().any(|id| id == split.source.as_str())
        {
            ids.extend(split.added.iter().map(|id| json!(id)));
        }
    }
}

fn follow_sorts(action: &mut Value, split: &Split) {
    let sorts = action
        .get_mut("parameters")
        .and_then(|parameters| parameters.get_mut("active_sorts"))
        .and_then(Value::as_array_mut);
    let Some(sorts) = sorts else {
        return;
    };
    let source = sorts
        .iter()
        .find(|sort| sort["visual_id"] == split.source.as_str())
        .cloned();
    if let Some(source) = source {
        sorts.extend(split.added.iter().map(|id| {
            let mut sort = source.clone();
            sort["visual_id"] = json!(id);
            sort
        }));
    }
}

pub(crate) fn follow_panels(interaction: &mut InteractionIR, splits: &[Split]) {
    for split in splits {
        for filter in &mut interaction.global_filters {
            add_ids(&mut filter.target_visual_ids, split);
        }
        for page in &mut interaction.pages {
            for action in &mut page.navigations {
                follow_navigation(action, split);
                follow_sorts(action, split);
            }
            if page.page_id != split.page_id {
                continue;
            }
            for filter in &mut page.filters {
                add_ids(&mut filter.target_visual_ids, split);
            }
            let mut copies = Vec::new();
            for rule in &mut page.cross_filters {
                add_ids(&mut rule.target_visual_ids, split);
                if rule.source_visual_id != split.source {
                    continue;
                }
                for id in &split.added {
                    let mut copy = rule.clone();
                    copy.rule_id = format!("{}::{id}", rule.rule_id);
                    copy.source_visual_id.clone_from(id);
                    copies.push(copy);
                }
            }
            page.cross_filters.extend(copies);
        }
    }
}

pub(crate) fn name_sources(notes: &mut [BTreeMap<String, String>], splits: &[Split]) {
    for source in notes.iter_mut().filter_map(|note| note.get_mut("source")) {
        let found = splits.iter().find_map(|split| {
            split.added.iter().find_map(|id| {
                let rest = source.strip_prefix(id.as_str())?;
                (rest.is_empty() || rest.starts_with("::"))
                    .then(|| format!("{}{rest}", split.source))
            })
        });
        if let Some(found) = found {
            *source = found;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn view(origin: &str, properties: Value) -> PresentationIR {
        let bound = |role: &str, field: &str| json!({"binding_id": format!("v::{role}_0"), "field_name": field, "role": role});
        let read = serde_json::from_value(json!({
            "schema_version": "1.0.0",
            "metadata": {"origin": origin},
            "pages": [{"page_id": "p", "name": "Page", "visuals": [
                {
                    "visual_id": "v",
                    "intent": "line",
                    "title": "Both",
                    "geometry": {"x": 10.0, "y": 20.0, "width": 400.0, "height": 326.0},
                    "properties": properties,
                    "bindings": [
                        bound("x_axis", "Item"),
                        bound("y_axis", "Sales"),
                        bound("y_axis_2", "Gain"),
                        bound("label", "Gain"),
                    ],
                },
                {"visual_id": "w", "intent": "table"},
            ]}],
        }));
        read.unwrap()
    }

    fn model() -> SemanticModel {
        let total = json!({"kind": "agg", "name": "sum"});
        let read = serde_json::from_value(json!({
            "schema_version": "2.0.0",
            "name": "m",
            "metrics": [
                {"name": "Sales", "expression": total},
                {"name": "Gain", "expression": total},
            ],
            "filters": [{
                "name": "f",
                "target": {"kind": "field_ref", "name": "Item"},
                "operator": "in",
                "values": ["a"],
                "applies_to": ["visual:V"],
            }],
        }));
        read.unwrap()
    }

    fn fields(visual: &VisualPresentation) -> Vec<(&str, &str)> {
        let bindings = visual.bindings.iter();
        bindings
            .map(|binding| (binding.binding_id.as_str(), binding.field_name.as_str()))
            .collect()
    }

    #[test]
    fn measures_with_their_own_axis_share_the_area_of_the_original() {
        let mut view = view("tableau", json!({"panel_marks": {"y_axis_2": "column"}}));
        let mut model = model();
        assert!(has_panels(&view, &model));
        let splits = split_panels(&mut view, &mut model);
        let [first, second, other] = view.pages[0].visuals.as_slice() else {
            panic!("two panels and the other visual");
        };
        assert_eq!(first.visual_id, "v");
        assert_eq!(second.visual_id, "v::panel_2");
        assert_eq!(other.visual_id, "w");
        assert_eq!(
            (first.intent.as_str(), second.intent.as_str()),
            ("line", "column")
        );
        assert_eq!(
            fields(first),
            [("v::x_axis_0", "Item"), ("v::y_axis_0", "Sales")]
        );
        assert_eq!(
            fields(second),
            [
                ("v::panel_2::x_axis_0", "Item"),
                ("v::panel_2::y_axis_2_0", "Gain"),
                ("v::panel_2::label_0", "Gain"),
            ]
        );
        assert_eq!((first.geometry.y, first.geometry.height), (20.0, 176.0));
        assert_eq!((second.geometry.y, second.geometry.height), (196.0, 150.0));
        assert_eq!(second.geometry.width, 400.0);
        assert_eq!(second.properties["display_style"]["show_title"], false);
        assert_eq!(second.properties["axes"]["value"]["title"], "Gain");
        assert_eq!(
            model.filters[0].applies_to,
            ["visual:V", "visual:v::panel_2"]
        );
        let mut notes = vec![
            BTreeMap::from([("source".to_owned(), "v::panel_2".to_owned())]),
            BTreeMap::from([("source".to_owned(), "w".to_owned())]),
        ];
        name_sources(&mut notes, &splits);
        assert_eq!(
            (notes[0]["source"].as_str(), notes[1]["source"].as_str()),
            ("v", "w")
        );
    }

    #[test]
    fn a_panel_never_takes_the_name_of_another_visual() {
        let mut view = view("tableau", json!({}));
        view.pages[0].visuals[1].visual_id = "V::panel_2".to_owned();
        let splits = split_panels(&mut view, &mut model());
        assert_eq!(splits[0].added, ["v::panel_2_"]);
    }

    #[test]
    fn panels_keep_the_categories_a_table_calculation_leaves_blank() {
        for op in ["", "along:difference"] {
            let mut view = view("tableau", json!({}));
            let mut model = model();
            if !op.is_empty() {
                model.metrics[1].expression =
                    serde_json::from_value(json!({"kind": "window", "op": op})).unwrap();
            }
            split_panels(&mut view, &mut model);
            for panel in &view.pages[0].visuals[..2] {
                assert_eq!(panel.properties[EVERY_CATEGORY] == true, !op.is_empty());
            }
        }
    }

    #[test]
    fn a_reference_line_stays_with_the_panel_that_draws_its_measure() {
        let line =
            |name: &str| json!({"compute": "average", "axis_measure": format!("measure:{name}")});
        let loose = json!({"compute": "constant", "value": 5.0});
        let mut view = view(
            "tableau",
            json!({"reference_lines": [line("Gain"), line("Sales"), loose]}),
        );
        assert!(has_lines(&view));
        place_lines(&mut view);
        view.pages[0].visuals[0].bindings[2].field_name = "Gain 2".into();
        view.pages[0].visuals[0].bindings[3].field_name = "Gain 2".into();
        let mut model = model();
        model.metrics[1].name = "Gain 2".into();
        split_panels(&mut view, &mut model);
        let kept = |index: usize| -> Vec<Value> {
            let visual: &VisualPresentation = &view.pages[0].visuals[index];
            let lines = visual.properties["reference_lines"].as_array().unwrap();
            lines
                .iter()
                .map(|line| line["axis_measure"].clone())
                .collect()
        };
        assert_eq!(kept(0), [json!("measure:Sales"), Value::Null]);
        assert_eq!(kept(1), [json!("measure:Gain")]);
        assert_eq!(view.pages[0].visuals[1].bindings[1].role, "y_axis");
    }

    #[test]
    fn charts_with_one_axis_stay_whole() {
        let shared = json!({"shared_axis": ["y_axis", "y_axis_2"]});
        assert!(!has_panels(&view("tableau", shared), &model()));
        assert!(!has_panels(&view("power_bi", json!({})), &model()));
    }

    #[test]
    fn actions_reach_every_panel() {
        let mut view = view("tableau", json!({}));
        let splits = split_panels(&mut view, &mut model());
        let rule = |id: &str, source: &str, target: &str| json!({"rule_id": id, "source_visual_id": source, "target_visual_ids": [target]});
        let condition = json!({"filter_id": "f", "target_field": "Item", "operator": "in", "target_visual_ids": ["v"]});
        let mut interaction: InteractionIR = serde_json::from_value(json!({
            "schema_version": "1.1.0",
            "global_filters": [condition],
            "pages": [{
                "page_id": "p",
                "filters": [condition],
                "cross_filters": [rule("out", "v", "w"), rule("in", "w", "v")],
                "navigations": [{"parameters": {"show": ["v"], "hide": ["w"]}}],
            }],
        }))
        .unwrap();
        follow_panels(&mut interaction, &splits);
        let both = ["v", "v::panel_2"];
        let page = &interaction.pages[0];
        assert_eq!(interaction.global_filters[0].target_visual_ids, both);
        assert_eq!(page.filters[0].target_visual_ids, both);
        assert_eq!(
            page.navigations[0]["parameters"],
            json!({"show": both, "hide": ["w"]})
        );
        let rules: Vec<(&str, &[String])> = page
            .cross_filters
            .iter()
            .map(|rule| (rule.source_visual_id.as_str(), &rule.target_visual_ids[..]))
            .collect();
        let (one, two) = (["w".to_owned()], both.map(str::to_owned));
        assert_eq!(
            rules,
            [("v", &one[..]), ("w", &two[..]), ("v::panel_2", &one[..])]
        );
    }
}
