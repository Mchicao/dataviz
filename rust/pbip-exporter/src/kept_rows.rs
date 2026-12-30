use crate::adapter::{SurrogateMap, contains_window, value_filter_target};
use crate::along::{Metrics, measure_dax, reads_along};
use crate::colors::{quoted, taken_names, unused_name};
use crate::dax::bracket_column;
use crate::model::{
    Dataset, FilterCondition, InteractionIR, Metric, PresentationIR, SemanticModel,
    VisualPresentation,
};
use crate::sheets::{has_value_filter, is_unavailable, read_sheet};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};

pub(crate) const HIDDEN_ROWS: &str = "hidden_rows";
const CHARTS_WITHOUT_TOTALS: &[&str] = &[
    "area",
    "bar",
    "column",
    "combo",
    "donut",
    "line",
    "percent_stacked_area",
    "percent_stacked_bar",
    "percent_stacked_column",
    "pie",
    "scatter",
    "stacked_area",
    "stacked_bar",
    "stacked_column",
    "treemap",
];

struct Reading<'a> {
    model: &'a SemanticModel,
    metrics: Metrics<'a>,
    interaction: &'a InteractionIR,
    page_id: &'a str,
    surrogates: &'a SurrogateMap,
    datasets: &'a HashMap<String, Dataset>,
}

fn is_only_for(condition: &FilterCondition, id: &str) -> bool {
    !condition.is_interactive_slicer
        && condition.scope == "visual"
        && condition.target_visual_ids == [id]
}

fn kept_test(name: &str, condition: &FilterCondition) -> Option<String> {
    let shown = bracket_column(name);
    if condition.operator == "is_not_null" {
        return Some(format!("NOT ISBLANK({shown})"));
    }
    let texts: Vec<String> = condition
        .values
        .iter()
        .filter_map(Value::as_str)
        .map(|text| format!("EXACT({shown}, {})", quoted(text)))
        .collect();
    if matches!(condition.operator.as_str(), "eq" | "equals" | "in")
        && !texts.is_empty()
        && texts.len() == condition.values.len()
    {
        return Some(format!("({})", texts.join(" || ")));
    }
    let numbers: Option<Vec<String>> = condition
        .values
        .iter()
        .map(|value| value.is_number().then(|| value.to_string()))
        .collect();
    let test = match (condition.operator.as_str(), numbers?.as_slice()) {
        ("between", [low, high]) => format!("{shown} >= {low} && {shown} <= {high}"),
        ("gt" | "greater_than", [limit]) => format!("{shown} > {limit}"),
        ("gte" | "greater_than_or_equals", [limit]) => format!("{shown} >= {limit}"),
        ("lt" | "less_than", [limit]) => format!("{shown} < {limit}"),
        ("lte" | "less_than_or_equals", [limit]) => format!("{shown} <= {limit}"),
        _ => return None,
    };
    Some(format!("NOT ISBLANK({shown}) && {test}"))
}

impl Reading<'_> {
    fn calculation(&self, condition: &FilterCondition) -> Option<&Metric> {
        let (kind, _, name) = value_filter_target(self.model, &condition.target_field)?;
        let metric = self.metrics.get(name.as_str()).copied()?;
        (kind == "measure" && reads_along(metric, &self.metrics)).then_some(metric)
    }

    fn can_hide_rows(&self, visual: &VisualPresentation) -> bool {
        let properties = &visual.properties;
        CHARTS_WITHOUT_TOTALS.contains(&visual.intent.as_str())
            && !is_unavailable(visual)
            && properties["keep_blank_rows"] != true
            && !properties["hidden_sorts"].is_array()
            && visual.bindings.iter().all(|binding| {
                let metric = self.metrics.get(binding.field_name.as_str());
                binding.aggregation.as_deref().is_none_or(str::is_empty)
                    && metric.is_none_or(|metric| {
                        metric.written.is_some()
                            || (binding.role != "color" && !contains_window(&metric.expression))
                    })
            })
            && !has_value_filter(
                self.model,
                &self.metrics,
                self.page_id,
                visual,
                Some(self.interaction),
            )
    }

    fn guard(
        &self,
        filters: &[FilterCondition],
        visual: &VisualPresentation,
        taken: &mut HashSet<String>,
    ) -> Option<(String, Vec<Metric>)> {
        let mut added: Vec<Metric> = Vec::new();
        let mut tests = Vec::new();
        for condition in filters
            .iter()
            .filter(|filter| is_only_for(filter, &visual.visual_id))
        {
            let Some(metric) = self.calculation(condition) else {
                continue;
            };
            if tests.is_empty() && !self.can_hide_rows(visual) {
                return None;
            }
            let sheet = read_sheet(
                self.model,
                visual,
                &self.metrics,
                self.surrogates,
                self.datasets,
            )
            .ok()?;
            let dax = Some(Ok(measure_dax(metric, &sheet, &self.metrics).ok()?));
            let known = self
                .model
                .metrics
                .iter()
                .chain(&added)
                .find(|metric| metric.written == dax);
            let name = if let Some(known) = known {
                known.name.clone()
            } else {
                let mut hidden = metric.clone();
                hidden.name = unused_name(&metric.name, taken);
                hidden.written = dax;
                hidden.hidden = true;
                let name = hidden.name.clone();
                added.push(hidden);
                name
            };
            tests.push(kept_test(&name, condition)?);
        }
        (!tests.is_empty()).then(|| (tests.join(" && "), added))
    }
}

fn read_when_kept(
    model: &mut SemanticModel,
    visual: &mut VisualPresentation,
    guard: &str,
    taken: &mut HashSet<String>,
) {
    for binding in &mut visual.bindings {
        let shown = model
            .metrics
            .iter()
            .find(|metric| metric.name == binding.field_name);
        let Some(mut metric) = shown.cloned() else {
            continue;
        };
        let label = metric.name.clone();
        let dax = format!("IF({guard}, {})", bracket_column(&label));
        metric.written = Some(Ok(dax));
        let known = model
            .metrics
            .iter()
            .find(|known| known.written == metric.written)
            .map(|known| known.name.clone());
        binding.field_name = known.unwrap_or_else(|| {
            metric.name = unused_name(&label, taken);
            let name = metric.name.clone();
            model.metrics.push(metric);
            name
        });
        binding.display_name.get_or_insert(label);
    }
}

pub(crate) fn write_kept_rows(
    model: &mut SemanticModel,
    view: &mut PresentationIR,
    interaction: &mut InteractionIR,
    surrogates: &SurrogateMap,
    datasets: &HashMap<String, Dataset>,
) {
    let mut taken = taken_names(model);
    let visuals = view.pages.iter_mut().flat_map(|page| {
        let id = &page.page_id;
        page.visuals.iter_mut().map(move |visual| (id, visual))
    });
    for (page_id, visual) in visuals {
        let Some(place) = interaction
            .pages
            .iter()
            .position(|page| page.page_id == *page_id)
        else {
            continue;
        };
        let filters = &interaction.pages[place].filters;
        let reading = Reading {
            model,
            metrics: model.metrics.iter().map(|m| (m.name.as_str(), m)).collect(),
            interaction,
            page_id,
            surrogates,
            datasets,
        };
        let Some((guard, added)) = reading.guard(filters, visual, &mut taken) else {
            continue;
        };
        let kept: Vec<FilterCondition> = filters
            .iter()
            .filter(|filter| {
                !is_only_for(filter, &visual.visual_id) || reading.calculation(filter).is_none()
            })
            .cloned()
            .collect();
        interaction.pages[place].filters = kept;
        model.metrics.extend(added);
        read_when_kept(model, visual, &guard, &mut taken);
        if !visual.properties.is_object() {
            visual.properties = json!({});
        }
        visual.properties[HIDDEN_ROWS] = json!(true);
    }
}

pub(crate) fn has_visual_filters(interaction: &InteractionIR) -> bool {
    let mut filters = interaction.pages.iter().flat_map(|page| &page.filters);
    filters.any(|filter| filter.scope == "visual" && filter.target_field.starts_with("measure:"))
}
