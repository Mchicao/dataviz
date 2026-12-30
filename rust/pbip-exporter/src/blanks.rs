use crate::conversions::{NEVER_BLANK, can_be_blank};
use crate::model::{Expression, SemanticModel};
use std::collections::HashSet;

const MAX_PASSES: usize = 32;

fn is_null(expression: &Expression) -> bool {
    expression.kind == "literal" && expression.value.is_null()
}

fn tested(condition: &Expression) -> Option<(&str, bool)> {
    let (operand, has_value) = match (
        condition.kind.as_str(),
        condition.op.as_str(),
        condition.children.as_slice(),
    ) {
        ("unary", "not", [inner]) => {
            return tested(inner).map(|(name, has_value)| (name, !has_value));
        }
        ("func", _, [operand]) if condition.name == "is_blank" => (operand, false),
        ("binary", "eq" | "ne", [operand, null]) if is_null(null) => {
            (operand, condition.op == "ne")
        }
        ("binary", "eq" | "ne", [null, operand]) if is_null(null) => {
            (operand, condition.op == "ne")
        }
        _ => return None,
    };
    (operand.kind == "measure_ref").then_some((operand.name.as_str(), has_value))
}

fn mark(expression: &mut Expression, never: &HashSet<String>, present: &mut Vec<String>) {
    match expression.kind.as_str() {
        "measure_ref" => {
            if never.contains(&expression.name) || present.contains(&expression.name) {
                expression.op = NEVER_BLANK.to_owned();
            }
        }
        "agg" | "lod" | "modify" | "window" => {
            for child in &mut expression.children {
                mark(child, never, &mut Vec::new());
            }
        }
        "conditional" => {
            let found = expression
                .children
                .first()
                .and_then(tested)
                .map(|(name, has_value)| (name.to_owned(), if has_value { 1 } else { 2 }));
            for (place, child) in expression.children.iter_mut().enumerate() {
                let known = present.len();
                if let Some((name, branch)) = &found
                    && place == *branch
                {
                    present.push(name.clone());
                }
                mark(child, never, present);
                present.truncate(known);
            }
        }
        _ => {
            for child in &mut expression.children {
                mark(child, never, present);
            }
        }
    }
}

pub(crate) fn mark_never_blank(model: &mut SemanticModel) {
    let mut never: HashSet<String> = model
        .parameters
        .iter()
        .map(|parameter| parameter.name.clone())
        .collect();
    for _ in 0..MAX_PASSES {
        let known = never.len();
        for metric in &mut model.metrics {
            mark(&mut metric.expression, &never, &mut Vec::new());
            if !can_be_blank(&metric.expression) {
                never.insert(metric.name.clone());
            }
        }
        if never.len() == known {
            return;
        }
    }
}
