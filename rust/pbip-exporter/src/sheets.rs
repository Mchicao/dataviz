use crate::adapter::{SurrogateMap, is_selection_of, qualified_field, value_filter_target};
use crate::along::{Column, Metrics, Sheet, Sort, measure_dax, reads_along};
use crate::colors::{taken_names, unused_name};
use crate::model::{
    DataBinding, Dataset, Entity, Expression, Field, FilterCondition, InteractionIR, Metric,
    PresentationIR, SemanticModel, VisualPresentation, py_repr_str,
};
use crate::months::numbered_month;
use crate::pbir::aggregate_function;
use serde_json::Value;
use std::collections::{HashMap, HashSet};

type Refused<T> = Result<T, String>;
type Written = Vec<(Refused<String>, String)>;

const UNSEEN: &str = "a table calculation needs a visual that shows it";
const TWO_TABLES: &str = "a table calculation runs across fields of two tables";
const FILTERED: &str = "a value filter of the visual changes the rows of a table calculation";
const UNREAD_ORDER: &str = "the order of the sheet cannot be read";

fn letter_class(letter: char) -> Option<(u8, char)> {
    match letter {
        ' ' => Some((0, letter)),
        '0'..='9' => Some((1, letter)),
        'a'..='z' | 'A'..='Z' => Some((2, letter.to_ascii_lowercase())),
        _ => None,
    }
}

fn is_ordered_pair(first: &str, second: &str) -> bool {
    let different = first
        .chars()
        .zip(second.chars())
        .find(|(left, right)| left != right);
    match different {
        None => true,
        Some((left, right)) => matches!(
            (letter_class(left), letter_class(right)),
            (Some(left), Some(right)) if left < right
        ),
    }
}

fn add_texts(
    expression: &Expression,
    entity: &Entity,
    dataset: &Dataset,
    depth: usize,
    out: &mut HashSet<String>,
) -> bool {
    if depth > 16 {
        return false;
    }
    match expression.kind.as_str() {
        "literal" => match &expression.value {
            Value::Null => true,
            Value::String(text) => {
                out.insert(text.clone());
                true
            }
            _ => false,
        },
        "conditional" => expression
            .children
            .iter()
            .skip(1)
            .all(|child| add_texts(child, entity, dataset, depth + 1, out)),
        "field_ref" => {
            let field = entity
                .fields
                .iter()
                .find(|field| field.name == expression.name);
            match field.map(|field| &field.expression) {
                Some(Some(formula)) => add_texts(formula, entity, dataset, depth + 1, out),
                Some(None) => add_column(&expression.name, dataset, out),
                None => false,
            }
        }
        _ => false,
    }
}

fn add_column(name: &str, dataset: &Dataset, out: &mut HashSet<String>) -> bool {
    let Some(index) = dataset.columns.iter().position(|column| column == name) else {
        return false;
    };
    let mut is_text = true;
    let read = dataset.each_row(Some(&[index]), |row| {
        match row.get(index) {
            None | Some(Value::Null) => {}
            Some(Value::String(text)) => {
                if !out.contains(text) {
                    out.insert(text.clone());
                }
            }
            Some(_) => is_text = false,
        }
        is_text
    });
    read.is_ok() && is_text
}

fn keeps_order(entity: &Entity, field: &Field, datasets: &HashMap<String, Dataset>) -> bool {
    if matches!(
        field.data_type.as_str(),
        "integer" | "decimal" | "boolean" | "date" | "datetime" | "timestamp" | "time"
    ) {
        return true;
    }
    let Some(dataset) = datasets
        .get(&entity.name)
        .filter(|dataset| !dataset.rows.is_empty())
    else {
        return false;
    };
    let mut texts = HashSet::new();
    let is_known = match &field.expression {
        Some(formula) => add_texts(formula, entity, dataset, 0, &mut texts),
        None => add_column(&field.name, dataset, &mut texts),
    };
    let mut texts: Vec<String> = texts.into_iter().collect();
    texts.sort_unstable();
    is_known
        && texts
            .windows(2)
            .all(|pair| is_ordered_pair(&pair[0], &pair[1]))
}

fn sorts(
    visual: &VisualPresentation,
    bindings: &[(Option<Column>, &DataBinding)],
) -> Refused<Vec<Sort>> {
    let read = |direction: Option<&str>| match direction {
        Some("asc") => Ok(false),
        Some("desc") => Ok(true),
        _ => Err(UNREAD_ORDER.to_owned()),
    };
    if let Some(sorts) = visual.properties["query_sort"].as_array() {
        return sorts
            .iter()
            .map(|sort| {
                Ok(Sort {
                    expression: serde_json::from_value(sort["expression"].clone())
                        .map_err(|_| UNREAD_ORDER)?,
                    is_desc: read(sort["direction"].as_str())?,
                })
            })
            .collect();
    }
    bindings
        .iter()
        .filter(|(_, binding)| binding.sort_order.is_some())
        .map(|(column, binding)| {
            let is_aggregated = binding
                .aggregation
                .as_deref()
                .is_some_and(|s| !s.is_empty());
            if is_aggregated {
                return Err(UNREAD_ORDER.to_owned());
            }
            let (kind, name) = match column {
                Some(column) => ("field_ref", column.shown_name.clone()),
                None => ("measure_ref", binding.field_name.clone()),
            };
            Ok(Sort {
                expression: Expression {
                    kind: kind.into(),
                    value: Value::Null,
                    data_type: "unknown".into(),
                    name,
                    entity: String::new(),
                    op: String::new(),
                    distinct: false,
                    children: Vec::new(),
                },
                is_desc: read(binding.sort_order.as_deref())?,
            })
        })
        .collect()
}

pub(crate) fn read_sheet(
    model: &SemanticModel,
    visual: &VisualPresentation,
    metrics: &Metrics<'_>,
    surrogates: &SurrogateMap,
    datasets: &HashMap<String, Dataset>,
) -> Refused<Sheet> {
    let mut table = "";
    let mut columns: Vec<Column> = Vec::new();
    let mut read = Vec::new();
    for binding in &visual.bindings {
        let name = binding.field_name.as_str();
        if let Some(function) = binding.aggregation.as_deref().filter(|s| !s.is_empty()) {
            if aggregate_function(function).is_none() {
                return Err(format!(
                    "the visual groups by {} of {}",
                    function,
                    py_repr_str(name)
                ));
            }
            read.push((None, binding));
            continue;
        }
        if metrics.contains_key(name) {
            read.push((None, binding));
            continue;
        }
        let mut owners = model.entities.iter().filter_map(|entity| {
            entity
                .fields
                .iter()
                .find(|field| field.name == name)
                .map(|field| (entity, field))
        });
        let Some((entity, field)) = qualified_field(model, name)
            .or_else(|| owners.next().filter(|_| owners.next().is_none()))
        else {
            return Err(format!(
                "the visual shows {}, which is not a column",
                py_repr_str(name)
            ));
        };
        if !table.is_empty() && table != entity.name {
            return Err(TWO_TABLES.into());
        }
        table = &entity.name;
        let surrogate = surrogates.get(&(entity.name.clone(), field.name.clone()));
        let stored = surrogate
            .and_then(|name| entity.fields.iter().find(|field| field.name == *name))
            .unwrap_or(field);
        let source = numbered_month(entity, field).unwrap_or(field);
        let column = Column {
            name: stored.name.clone(),
            shown_name: source.name.clone(),
            expression: source.expression.clone(),
            keeps_order: keeps_order(entity, stored, datasets),
        };
        if columns.iter().all(|known| known.name != column.name) {
            columns.push(column.clone());
        }
        read.push((Some(column), binding));
    }
    if columns.is_empty() {
        return Err(UNSEEN.into());
    }
    Ok(Sheet {
        table: table.to_owned(),
        sorts: sorts(visual, &read)?,
        columns,
    })
}

pub(crate) fn has_value_filter(
    model: &SemanticModel,
    metrics: &Metrics<'_>,
    page_id: &str,
    visual: &VisualPresentation,
    interaction: Option<&InteractionIR>,
) -> bool {
    let id = visual.visual_id.as_str();
    let applies = |condition: &&FilterCondition| {
        condition
            .target_visual_ids
            .iter()
            .any(|target| target == id)
            || is_selection_of(condition, id)
    };
    interaction
        .into_iter()
        .flat_map(|interaction| {
            interaction
                .pages
                .iter()
                .filter(|page| page.page_id == page_id)
                .flat_map(|page| &page.filters)
                .chain(&interaction.global_filters)
        })
        .filter(applies)
        .any(|condition| {
            let target = condition.target_field.as_str();
            let measure = match value_filter_target(model, target) {
                Some((kind, _, name)) if kind == "measure" => metrics.get(name.as_str()),
                Some(_) => return condition.operator != "top_n",
                None => metrics.get(target),
            };
            condition.operator != "top_n"
                && measure.is_some_and(|metric| !reads_along(metric, metrics))
        })
        || model
            .filters
            .iter()
            .any(|filter| filter.target.kind == "measure_ref")
}

pub(crate) fn is_unavailable(visual: &VisualPresentation) -> bool {
    visual.properties["query_unavailable_reason"]
        .as_str()
        .is_some_and(|reason| !reason.is_empty())
}

pub(crate) fn has_table_calculations(model: &SemanticModel) -> bool {
    let metrics: Metrics<'_> = model.metrics.iter().map(|m| (m.name.as_str(), m)).collect();
    model
        .metrics
        .iter()
        .any(|metric| reads_along(metric, &metrics))
}

pub(crate) fn write_table_calculations(
    model: &mut SemanticModel,
    view: Option<&mut PresentationIR>,
    interaction: Option<&InteractionIR>,
    surrogates: &SurrogateMap,
    datasets: &HashMap<String, Dataset>,
) {
    let metrics: Metrics<'_> = model.metrics.iter().map(|m| (m.name.as_str(), m)).collect();
    let mut written: HashMap<String, Written> = metrics
        .iter()
        .filter(|(_, metric)| reads_along(metric, &metrics))
        .map(|(name, _)| ((*name).to_owned(), Vec::new()))
        .collect();
    let mut taken = taken_names(model);
    let visuals = view
        .into_iter()
        .flat_map(|view| &mut view.pages)
        .flat_map(|page| {
            let id = &page.page_id;
            page.visuals.iter_mut().map(move |visual| (id, visual))
        });
    for (page_id, visual) in visuals {
        let is_shown = visual
            .bindings
            .iter()
            .any(|binding| written.contains_key(&binding.field_name));
        if !is_shown || is_unavailable(visual) {
            continue;
        }
        let sheet = if has_value_filter(model, &metrics, page_id, visual, interaction) {
            Err(FILTERED.to_owned())
        } else {
            read_sheet(model, visual, &metrics, surrogates, datasets)
        };
        for binding in &mut visual.bindings {
            let Some(forms) = written.get_mut(&binding.field_name) else {
                continue;
            };
            let Some(metric) = metrics.get(binding.field_name.as_str()) else {
                continue;
            };
            let dax = sheet
                .as_ref()
                .map_err(Clone::clone)
                .and_then(|sheet| measure_dax(metric, sheet, &metrics));
            let known = forms.iter().find(|(form, _)| *form == dax);
            let name = match known {
                Some((_, name)) => name.clone(),
                None => {
                    let name = if forms.is_empty() {
                        metric.name.clone()
                    } else {
                        unused_name(&metric.name, &mut taken)
                    };
                    forms.push((dax, name.clone()));
                    name
                }
            };
            if name != metric.name {
                binding
                    .display_name
                    .get_or_insert_with(|| metric.name.clone());
                binding.field_name = name;
            }
        }
    }
    let mut metrics: Vec<Metric> = Vec::with_capacity(model.metrics.len());
    for metric in &model.metrics {
        let Some(forms) = written.remove(&metric.name) else {
            metrics.push(metric.clone());
            continue;
        };
        if forms.is_empty() {
            let mut metric = metric.clone();
            metric.written = Some(Err(UNSEEN.into()));
            metrics.push(metric);
        }
        for (dax, name) in forms {
            let mut metric = metric.clone();
            metric.name = name;
            metric.written = Some(dax);
            metrics.push(metric);
        }
    }
    model.metrics = metrics;
}
