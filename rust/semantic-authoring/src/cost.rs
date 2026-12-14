use crate::authoring::OpKind;
use crate::coherence::{
    CUSTOM_VISUAL_SPEC_PROPERTY, CustomVisualCostSpec, parse_custom_visual_cost_spec,
};
use crate::ir::id_of;
use crate::presentation::{PresentationOperation, PresentationTarget};
use crate::value::{
    Budget, EngineError, Object, Work, is_integer_text, normalized_integer, ordered, string, text,
};
use dataviz_custom_visual::Cost;
use serde_json::Value;

pub const COST_BASIS: &str = "declared_output_cardinality";

pub const SOURCE_SCAN_COST_WARNING: &str = "Estimated from declared output cardinality only; the source scan/connector \
     cost can be higher and depends on the connector.";

const MAX_SERIALIZED_ESTIMATE_OVERHEAD_BYTES: usize = 2048;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CostBudgets {
    pub render_unit_budget: i64,
    pub query_cell_budget: i64,
}

fn integer(object: &Object, key: &str) -> Result<i64, EngineError> {
    let Some(number) = object.get(key).and_then(Value::as_number) else {
        return Err(EngineError::invalid(
            "invalid_request",
            format!("request {key} must be an int"),
        ));
    };
    let text = number.as_str();
    if is_integer_text(text) {
        let value = normalized_integer(text).parse::<i64>().map_err(|_| {
            EngineError::invalid(
                "budget_out_of_range",
                format!("request {key} exceeds the supported integer range"),
            )
        })?;
        return Ok(value);
    }
    Err(EngineError::invalid(
        "invalid_request",
        format!("request {key} must be an int"),
    ))
}

pub fn parse_budgets(object: &Object) -> Result<CostBudgets, EngineError> {
    Ok(CostBudgets {
        render_unit_budget: integer(object, "render_unit_budget")?,
        query_cell_budget: integer(object, "query_cell_budget")?,
    })
}

fn estimate_value(
    page_id: &str,
    visual_id: &str,
    operation: &str,
    spec: &CustomVisualCostSpec,
    numbers: &Cost,
    budgets: CostBudgets,
) -> Value {
    let roles = Value::Array(spec.roles.iter().map(|role| string(role.clone())).collect());
    let count = |value: i64| Value::from(value);
    ordered(vec![
        ("page_id", string(page_id)),
        ("visual_id", string(visual_id)),
        ("operation", string(operation)),
        ("max_data_points", count(spec.max_data_points)),
        ("layer_count", count(spec.layer_render_units.len() as i64)),
        ("referenced_roles", roles),
        ("estimated_query_cells", count(numbers.query_cells)),
        ("estimated_render_units", count(numbers.render_units)),
        ("render_unit_budget", count(budgets.render_unit_budget)),
        ("query_cell_budget", count(budgets.query_cell_budget)),
        ("level", string(numbers.level)),
        (
            "requires_user_confirmation",
            Value::Bool(numbers.level == "high"),
        ),
    ])
}

pub fn estimate_custom_visual(
    spec: &Value,
    page_id: &str,
    visual_id: &str,
    operation: &str,
    budgets: CostBudgets,
) -> Result<Value, EngineError> {
    let parsed = parse_custom_visual_cost_spec(spec)?;
    let numbers = parsed.estimate_cost(budgets.render_unit_budget, budgets.query_cell_budget);
    Ok(estimate_value(
        page_id, visual_id, operation, &parsed, &numbers, budgets,
    ))
}

fn operation_visuals<'a>(
    operation: &'a PresentationOperation,
) -> Box<dyn Iterator<Item = (&'a str, &'a Value)> + 'a> {
    let Some(payload) = operation.payload.as_ref() else {
        return Box::new(std::iter::empty());
    };
    match &operation.target {
        PresentationTarget::Visual { page_id } => {
            Box::new(std::iter::once((page_id.as_str(), payload)))
        }
        PresentationTarget::Page => Box::new(
            payload["visuals"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|visual| (id_of(payload, "page_id"), visual)),
        ),
    }
}

pub fn estimate_presentation_operations(
    operations: &[PresentationOperation],
    budgets: CostBudgets,
) -> Result<Value, EngineError> {
    let mut visuals: Vec<Value> = Vec::new();
    let mut query_total: i64 = 0;
    let mut render_total: i64 = 0;
    let mut any_high = false;
    for operation in operations {
        if operation.kind == OpKind::Remove {
            continue;
        }
        for (page_id, visual) in operation_visuals(operation) {
            if text(visual, "intent") != "custom_visual" {
                continue;
            }
            let raw_spec = &visual["properties"][CUSTOM_VISUAL_SPEC_PROPERTY];
            if raw_spec.is_null() {
                continue;
            }
            let spec = parse_custom_visual_cost_spec(raw_spec)?;
            let numbers = spec.estimate_cost(budgets.render_unit_budget, budgets.query_cell_budget);
            any_high = any_high || numbers.level == "high";
            query_total = query_total
                .checked_add(numbers.query_cells)
                .ok_or_else(|| EngineError::bounds("overflow", "query cell total overflowed"))?;
            render_total = render_total
                .checked_add(numbers.render_units)
                .ok_or_else(|| EngineError::bounds("overflow", "render unit total overflowed"))?;
            visuals.push(estimate_value(
                page_id,
                id_of(visual, "visual_id"),
                operation.kind.label(),
                &spec,
                &numbers,
                budgets,
            ));
        }
    }
    let empty = visuals.is_empty();
    let report_level = if any_high { "high" } else { "normal" };
    let count = |value: i64| Value::from(value);
    Ok(ordered(vec![
        ("basis", string(COST_BASIS)),
        ("level", string(report_level)),
        (
            "requires_user_confirmation",
            Value::Bool(report_level == "high"),
        ),
        (
            "budgets",
            ordered(vec![
                ("render_units", count(budgets.render_unit_budget)),
                ("query_cells", count(budgets.query_cell_budget)),
            ]),
        ),
        (
            "totals",
            ordered(vec![
                ("custom_visual_count", count(visuals.len() as i64)),
                ("estimated_query_cells", count(query_total)),
                ("estimated_render_units", count(render_total)),
            ]),
        ),
        ("visuals", Value::Array(visuals)),
        (
            "warnings",
            if empty {
                Value::Array(vec![])
            } else {
                Value::Array(vec![string(SOURCE_SCAN_COST_WARNING)])
            },
        ),
    ]))
}

pub fn cost_preflight_value(value: &Value, budget: &Budget) -> Result<(), EngineError> {
    cost_preflight_values(std::iter::once(value), budget)
}

fn cost_preflight_values<'a>(
    values: impl Iterator<Item = &'a Value>,
    budget: &Budget,
) -> Result<(), EngineError> {
    let mut work = Work::new(budget.max_work);
    let mut nodes: usize = 0;
    let mut scalar_bytes: usize = 0;
    for value in values {
        let mut stack: Vec<(&Value, usize)> = vec![(value, 0)];
        while let Some((item, depth)) = stack.pop() {
            nodes += 1;
            if nodes > budget.max_nodes {
                return Err(EngineError::bounds(
                    "nodes",
                    "request exceeds the node budget",
                ));
            }
            match item {
                Value::String(text) => {
                    scalar_bytes = scalar_bytes.saturating_add(text.len());
                    if scalar_bytes > budget.max_input_bytes {
                        return Err(EngineError::bounds(
                            "scalar_bytes",
                            "request exceeds the scalar byte budget",
                        ));
                    }
                }
                Value::Number(number) => {
                    let text = number.as_str();
                    if is_integer_text(text) && normalized_integer(text).parse::<i64>().is_err() {
                        return Err(EngineError::bounds(
                            "int_bits",
                            "request integer exceeds the supported integer range",
                        ));
                    }
                }
                Value::Array(items) => {
                    work.spend(items.len())?;
                    let child_depth = depth + 1;
                    if child_depth > budget.max_depth {
                        return Err(EngineError::bounds(
                            "depth",
                            "request exceeds the nesting depth budget",
                        ));
                    }
                    stack.extend(items.iter().rev().map(|item| (item, child_depth)));
                }
                Value::Object(entries) => {
                    work.spend(entries.len())?;
                    for key in entries.keys() {
                        scalar_bytes = scalar_bytes.saturating_add(key.len());
                    }
                    if scalar_bytes > budget.max_input_bytes {
                        return Err(EngineError::bounds(
                            "scalar_bytes",
                            "request exceeds the scalar byte budget",
                        ));
                    }
                    let child_depth = depth + 1;
                    if child_depth > budget.max_depth {
                        return Err(EngineError::bounds(
                            "depth",
                            "request exceeds the nesting depth budget",
                        ));
                    }
                    stack.extend(entries.values().rev().map(|item| (item, child_depth)));
                }
                Value::Null | Value::Bool(_) => {}
            }
        }
    }
    work.spend(nodes)?;
    Ok(())
}

pub fn cost_preflight_operations(
    operations: &[PresentationOperation],
    budget: &Budget,
) -> Result<(), EngineError> {
    cost_preflight_values(
        operations
            .iter()
            .filter_map(|operation| operation.payload.as_ref()),
        budget,
    )?;
    let mut output_bytes: usize = 512;
    for operation in operations {
        if operation.kind == OpKind::Remove {
            continue;
        }
        for (page_id, visual) in operation_visuals(operation) {
            if text(visual, "intent") == "custom_visual"
                && !visual["properties"][CUSTOM_VISUAL_SPEC_PROPERTY].is_null()
            {
                let identifiers = page_id
                    .len()
                    .saturating_add(id_of(visual, "visual_id").len());
                output_bytes = output_bytes.saturating_add(
                    identifiers
                        .saturating_mul(6)
                        .saturating_add(MAX_SERIALIZED_ESTIMATE_OVERHEAD_BYTES),
                );
                if output_bytes > budget.max_output_bytes {
                    return Err(EngineError::bounds(
                        "output_bytes",
                        "cost report exceeds output admission budget",
                    ));
                }
            }
        }
    }
    Ok(())
}
