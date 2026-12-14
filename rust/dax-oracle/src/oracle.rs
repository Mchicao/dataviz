use crate::model::{Expr, Request, Res, Scalar, Work, python_repr_str, reject};
use std::collections::HashMap;

pub const DEFAULT_TOLERANCE: f64 = 0.001;

pub struct VisualOracle {
    pub visual_id: String,
    pub measure: String,
    pub expected_value: Option<f64>,
    pub tolerance: f64,
    pub status: &'static str,
    pub reason: Option<String>,
}

fn kind_reason(kind: &str) -> String {
    match kind {
        "field_ref" => "referencia a campo sin datos o fixtures para evaluarla".to_owned(),
        "agg" => "agregación dependiente de datos sin fixtures".to_owned(),
        "measure_ref" => "depende del valor de otra medida".to_owned(),
        "parameter_ref" => "depende de un parámetro".to_owned(),
        _ => format!("expresión no constante: kind={}", python_repr_str(kind)),
    }
}

fn literal_value(scalar: &Scalar) -> Res<Result<f64, String>> {
    match scalar {
        Scalar::Int(raw) => {
            let value = raw
                .parse::<f64>()
                .map_err(|_| crate::model::Fail::Reject("invalid_int_scalar"))?;
            if !value.is_finite() {
                return reject("nonfinite_result");
            }
            Ok(Ok(value))
        }
        Scalar::Float(value) => {
            if !value.is_finite() {
                return reject("nonfinite_result");
            }
            Ok(Ok(*value))
        }
        Scalar::NonFinite(_) => reject("nonfinite_result"),
        Scalar::Null => Ok(Err("constante no numérica: None".to_owned())),
        Scalar::Bool(flag) => Ok(Err(format!(
            "constante no numérica: {}",
            if *flag { "True" } else { "False" }
        ))),
        Scalar::Str(text) => Ok(Err(format!(
            "constante no numérica: {}",
            python_repr_str(text)
        ))),
    }
}

pub fn fold_constant(expr: &Expr, work: &mut Work) -> Res<(Option<f64>, Option<String>)> {
    enum Task<'a> {
        Eval(&'a Expr),
        Unary(&'a str),
        BinaryLeft(&'a Expr, &'a str),
        BinaryApply(f64, &'a str),
    }

    let mut stack = vec![Task::Eval(expr)];
    let mut current: Option<f64> = None;

    while let Some(task) = stack.pop() {
        work.tick()?;
        match task {
            Task::Eval(node) => match node.kind.as_str() {
                "literal" => match literal_value(&node.value)? {
                    Ok(value) => current = Some(value),
                    Err(reason) => return Ok((None, Some(reason))),
                },
                "unary" => {
                    if node.children.len() != 1 {
                        return reject("invalid_expression_node");
                    }
                    stack.push(Task::Unary(&node.op));
                    stack.push(Task::Eval(&node.children[0]));
                }
                "binary" => {
                    if node.children.len() != 2 {
                        return reject("invalid_expression_node");
                    }
                    stack.push(Task::BinaryLeft(&node.children[1], &node.op));
                    stack.push(Task::Eval(&node.children[0]));
                }
                other => return Ok((None, Some(kind_reason(other)))),
            },
            Task::Unary(op) => {
                let Some(operand) = current.take() else {
                    return reject("internal_fold_state");
                };
                if op != "neg" {
                    return Ok((
                        None,
                        Some(format!(
                            "operador unario no aritmético: {}",
                            python_repr_str(op)
                        )),
                    ));
                }
                let value = -operand;
                if !value.is_finite() {
                    return reject("nonfinite_result");
                }
                current = Some(value);
            }
            Task::BinaryLeft(right_expr, op) => {
                let Some(left) = current.take() else {
                    return reject("internal_fold_state");
                };
                stack.push(Task::BinaryApply(left, op));
                stack.push(Task::Eval(right_expr));
            }
            Task::BinaryApply(left, op) => {
                let Some(right) = current.take() else {
                    return reject("internal_fold_state");
                };
                let value = match op {
                    "add" => left + right,
                    "sub" => left - right,
                    "mul" => left * right,
                    "div" => {
                        if right == 0.0 {
                            return Ok((
                                None,
                                Some("división por cero en expresión constante".to_owned()),
                            ));
                        }
                        left / right
                    }
                    _ => {
                        return Ok((
                            None,
                            Some(format!(
                                "operador binario no aritmético: {}",
                                python_repr_str(op)
                            )),
                        ));
                    }
                };
                if !value.is_finite() {
                    return reject("nonfinite_result");
                }
                current = Some(value);
            }
        }
    }

    let Some(value) = current else {
        return reject("internal_fold_state");
    };
    Ok((Some(value), None))
}

fn visual_oracle(
    visual_id: &str,
    measure: &str,
    value: Option<f64>,
    reason: Option<String>,
) -> VisualOracle {
    VisualOracle {
        visual_id: visual_id.to_owned(),
        measure: measure.to_owned(),
        expected_value: value,
        tolerance: DEFAULT_TOLERANCE,
        status: if value.is_some() {
            "expected"
        } else {
            "not_evaluable"
        },
        reason,
    }
}

pub fn extract_visual_oracles(request: &Request, work: &mut Work) -> Res<Vec<VisualOracle>> {
    let mut expressions: HashMap<&str, &Expr> = HashMap::with_capacity(request.metrics.len());
    for metric in &request.metrics {
        work.tick()?;
        expressions.insert(metric.name.as_str(), &metric.expression);
    }

    let mut oracles = Vec::new();
    for visual in &request.visuals {
        work.tick()?;
        let reference = visual
            .data_roles
            .iter()
            .rev()
            .find(|(role, _)| role == "value")
            .map(|(_, val)| val.as_str())
            .unwrap_or("");
        let Some(measure) = reference.strip_prefix("measure:") else {
            continue;
        };
        let Some(expr) = expressions.get(measure) else {
            oracles.push(visual_oracle(
                &visual.name,
                measure,
                None,
                Some("medida no declarada en la IR semántica".to_owned()),
            ));
            continue;
        };
        let (value, reason) = fold_constant(expr, work)?;
        oracles.push(visual_oracle(&visual.name, measure, value, reason));
    }
    Ok(oracles)
}
