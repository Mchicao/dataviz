use crate::authoring::{Change, Operation, diff, materialize};
use crate::batch::{BatchRequest, check_operation_total, materialize_batch};
use crate::coherence::validate_coherence;
use crate::cost::{
    CostBudgets, cost_preflight_operations, cost_preflight_value, estimate_custom_visual,
    estimate_presentation_operations, parse_budgets,
};
use crate::interaction::{InteractionOperation, materialize_interactions, parse_interaction};
use crate::model::SemanticModel;
use crate::presentation::{PresentationOperation, materialize_presentation, parse_presentation};
use crate::value::{Budget, EngineError, Object, check_keys, ordered, prescan, string};
use serde::Deserialize;
use serde_json::Value;

pub const PROTOCOL: &str = "dataviz.semantic_authoring.v1";

enum Request {
    Materialize {
        model: SemanticModel,
        operations: Vec<Operation>,
    },
    Preview {
        model: SemanticModel,
        operations: Vec<Operation>,
    },
    Diff {
        before: SemanticModel,
        after: SemanticModel,
    },
    Presentation {
        document: Value,
        operations: Vec<PresentationOperation>,
    },
    Interaction {
        document: Value,
        operations: Vec<InteractionOperation>,
    },
    Coherence {
        semantic: SemanticModel,
        presentation: Option<Value>,
        interaction: Option<Value>,
    },
    CostEstimate {
        spec: Value,
        page_id: String,
        visual_id: String,
        operation_kind: String,
        budgets: CostBudgets,
    },
    CostReport {
        operations: Vec<PresentationOperation>,
        budgets: CostBudgets,
    },
    Batch(Box<BatchRequest>),
}

fn parse_json(bytes: &[u8], budget: &Budget) -> Result<Value, EngineError> {
    prescan(bytes, budget)?;
    let mut deserializer = serde_json::Deserializer::from_slice(bytes);
    deserializer.disable_recursion_limit();
    let value = Value::deserialize(&mut deserializer)
        .and_then(|value| deserializer.end().map(|()| value))
        .map_err(|_| EngineError::invalid("invalid_json", "request is not valid JSON"))?;
    Ok(value)
}

fn model(object: &Object, key: &str) -> Result<SemanticModel, EngineError> {
    let raw = object.get(key).ok_or_else(|| {
        EngineError::invalid("invalid_request", format!("request {key} is required"))
    })?;
    SemanticModel::parse(raw).map_err(|message| EngineError::invalid("invalid_model", message))
}

fn required_value(object: &Object, key: &str) -> Result<Value, EngineError> {
    object.get(key).cloned().ok_or_else(|| {
        EngineError::invalid("invalid_request", format!("request {key} is required"))
    })
}

fn required_text(object: &Object, key: &str) -> Result<String, EngineError> {
    match object.get(key) {
        Some(Value::String(text)) => Ok(text.clone()),
        Some(_) => Err(EngineError::invalid(
            "invalid_request",
            format!("request {key} must be a string"),
        )),
        None => Err(EngineError::invalid(
            "invalid_request",
            format!("request {key} is required"),
        )),
    }
}

fn operation_items<'a>(object: &'a Object, key: &str) -> Result<&'a [Value], EngineError> {
    let Some(Value::Array(items)) = object.get(key) else {
        return Err(EngineError::invalid(
            "invalid_request",
            format!("request {key} must be a list"),
        ));
    };
    Ok(items)
}

fn parsed_operations<T>(
    object: &Object,
    key: &str,
    budget: &Budget,
    parse: fn(&Value) -> Result<T, String>,
) -> Result<Vec<T>, EngineError> {
    let items = operation_items(object, key)?;
    if items.len() > budget.max_operations {
        return Err(EngineError::bounds(
            "operations",
            "request exceeds the operation budget",
        ));
    }
    items
        .iter()
        .map(|item| {
            parse(item).map_err(|message| EngineError::invalid("invalid_operation", message))
        })
        .collect()
}

fn document(
    object: &Object,
    key: &str,
    code: &'static str,
    parse: fn(&Value) -> Result<Value, String>,
) -> Result<Option<Value>, EngineError> {
    match object.get(key) {
        None => Err(EngineError::invalid(
            "invalid_request",
            format!("request {key} is required"),
        )),
        Some(Value::Null) => Ok(None),
        Some(raw) => parse(raw)
            .map(Some)
            .map_err(|message| EngineError::invalid(code, message)),
    }
}

fn required_document(
    object: &Object,
    key: &str,
    code: &'static str,
    parse: fn(&Value) -> Result<Value, String>,
) -> Result<Value, EngineError> {
    document(object, key, code, parse)?.ok_or_else(|| {
        EngineError::invalid("invalid_request", format!("request {key} is required"))
    })
}

fn parse_request(value: &Value, budget: &Budget) -> Result<Request, EngineError> {
    let object = value
        .as_object()
        .ok_or_else(|| EngineError::invalid("invalid_request", "request must be an object"))?;
    if object.get("protocol").and_then(Value::as_str) != Some(PROTOCOL) {
        return Err(EngineError::invalid(
            "invalid_protocol",
            "request protocol is not supported",
        ));
    }
    let operation = object
        .get("operation")
        .and_then(Value::as_str)
        .unwrap_or("");
    let allowed: &[&str] = match operation {
        "materialize" | "preview" => &["protocol", "operation", "model", "ops"],
        "diff" => &["protocol", "operation", "before", "after"],
        "materialize_presentation" => &["protocol", "operation", "presentation", "ops"],
        "materialize_interactions" => &["protocol", "operation", "interaction", "ops"],
        "coherence" => &[
            "protocol",
            "operation",
            "semantic",
            "presentation",
            "interaction",
        ],
        "estimate_custom_visual" => &[
            "protocol",
            "operation",
            "spec",
            "page_id",
            "visual_id",
            "operation_kind",
            "render_unit_budget",
            "query_cell_budget",
        ],
        "estimate_presentation_operations" => &[
            "protocol",
            "operation",
            "ops",
            "render_unit_budget",
            "query_cell_budget",
        ],
        "materialize_batch" => &[
            "protocol",
            "operation",
            "semantic",
            "presentation",
            "interaction",
            "semantic_ops",
            "presentation_ops",
            "interaction_ops",
        ],
        _ => {
            return Err(EngineError::invalid(
                "invalid_request",
                "request operation is not supported",
            ));
        }
    };
    check_keys(object, allowed, "request")
        .map_err(|message| EngineError::invalid("invalid_request", message))?;
    Ok(match operation {
        "diff" => Request::Diff {
            before: model(object, "before")?,
            after: model(object, "after")?,
        },
        "preview" => Request::Preview {
            operations: parsed_operations(object, "ops", budget, Operation::parse)?,
            model: model(object, "model")?,
        },
        "materialize_presentation" => Request::Presentation {
            operations: parsed_operations(object, "ops", budget, PresentationOperation::parse)?,
            document: required_document(
                object,
                "presentation",
                "invalid_presentation",
                parse_presentation,
            )?,
        },
        "materialize_interactions" => Request::Interaction {
            operations: parsed_operations(object, "ops", budget, InteractionOperation::parse)?,
            document: required_document(
                object,
                "interaction",
                "invalid_interaction",
                parse_interaction,
            )?,
        },
        "coherence" => Request::Coherence {
            semantic: model(object, "semantic")?,
            presentation: document(
                object,
                "presentation",
                "invalid_presentation",
                parse_presentation,
            )?,
            interaction: document(
                object,
                "interaction",
                "invalid_interaction",
                parse_interaction,
            )?,
        },
        "estimate_custom_visual" => Request::CostEstimate {
            spec: required_value(object, "spec")?,
            page_id: required_text(object, "page_id")?,
            visual_id: required_text(object, "visual_id")?,
            operation_kind: required_text(object, "operation_kind")?,
            budgets: parse_budgets(object)?,
        },
        "estimate_presentation_operations" => Request::CostReport {
            operations: parsed_operations(object, "ops", budget, PresentationOperation::parse)?,
            budgets: parse_budgets(object)?,
        },
        "materialize_batch" => {
            let keys = ["semantic_ops", "presentation_ops", "interaction_ops"];
            let mut counts = [0usize; 3];
            for (count, key) in counts.iter_mut().zip(keys) {
                *count = operation_items(object, key)?.len();
            }
            check_operation_total(&counts, budget)?;
            Request::Batch(Box::new(BatchRequest {
                semantic_ops: parsed_operations(object, keys[0], budget, Operation::parse)?,
                presentation_ops: parsed_operations(
                    object,
                    keys[1],
                    budget,
                    PresentationOperation::parse,
                )?,
                interaction_ops: parsed_operations(
                    object,
                    keys[2],
                    budget,
                    InteractionOperation::parse,
                )?,
                semantic: model(object, "semantic")?,
                presentation: document(
                    object,
                    "presentation",
                    "invalid_presentation",
                    parse_presentation,
                )?,
                interaction: document(
                    object,
                    "interaction",
                    "invalid_interaction",
                    parse_interaction,
                )?,
            }))
        }
        _ => Request::Materialize {
            operations: parsed_operations(object, "ops", budget, Operation::parse)?,
            model: model(object, "model")?,
        },
    })
}

fn changes_value(changes: &[Change]) -> Value {
    Value::Array(
        changes
            .iter()
            .map(|change| {
                ordered(vec![
                    ("target", string(change.target.label())),
                    ("name", string(change.name.clone())),
                    ("kind", string(change.kind.label())),
                ])
            })
            .collect(),
    )
}

fn execute(bytes: &[u8], budget: &Budget) -> Result<Value, EngineError> {
    let value = parse_json(bytes, budget)?;
    let mut response = vec![("protocol", string(PROTOCOL)), ("status", string("ok"))];
    match parse_request(&value, budget)? {
        Request::Materialize { model, operations } => {
            response.push((
                "model",
                materialize(&model, &operations, budget)?.to_value(),
            ));
        }
        Request::Preview { model, operations } => {
            let after = materialize(&model, &operations, budget)?;
            let changes = diff(&model, &after);
            response.push(("model", after.to_value()));
            response.push(("changes", changes_value(&changes)));
        }
        Request::Diff { before, after } => {
            response.push(("changes", changes_value(&diff(&before, &after))))
        }
        Request::Presentation {
            document,
            operations,
        } => {
            response.push((
                "presentation",
                materialize_presentation(&document, &operations, budget)?,
            ));
        }
        Request::Interaction {
            document,
            operations,
        } => {
            response.push((
                "interaction",
                materialize_interactions(&document, &operations, budget)?,
            ));
        }
        Request::Coherence {
            semantic,
            presentation,
            interaction,
        } => {
            response.push((
                "checked",
                validate_coherence(&semantic, presentation.as_ref(), interaction.as_ref())?,
            ));
        }
        Request::CostEstimate {
            spec,
            page_id,
            visual_id,
            operation_kind,
            budgets,
        } => {
            cost_preflight_value(&spec, budget)?;
            response.push((
                "estimate",
                estimate_custom_visual(&spec, &page_id, &visual_id, &operation_kind, budgets)?,
            ));
        }
        Request::CostReport {
            operations,
            budgets,
        } => {
            cost_preflight_operations(&operations, budget)?;
            response.push((
                "report",
                estimate_presentation_operations(&operations, budgets)?,
            ));
        }
        Request::Batch(request) => {
            let batch = materialize_batch(*request, budget)?;
            response.push(("semantic", batch.semantic.to_value()));
            response.push(("presentation", batch.presentation.unwrap_or(Value::Null)));
            response.push(("interaction", batch.interaction.unwrap_or(Value::Null)));
            response.push(("checked", batch.checked.unwrap_or(Value::Null)));
        }
    }
    Ok(ordered(response))
}

pub fn error_response(error: &EngineError) -> Vec<u8> {
    let value = ordered(vec![
        ("protocol", string(PROTOCOL)),
        ("status", string(error.status.as_str())),
        ("code", string(error.code)),
        ("message", string(error.message.clone())),
    ]);
    serde_json::to_vec(&value).unwrap_or_default()
}

pub fn handle_request(bytes: &[u8], budget: &Budget) -> Vec<u8> {
    let encoded = execute(bytes, budget).and_then(|value| {
        serde_json::to_vec(&value)
            .map_err(|_| EngineError::invalid("encoding", "response could not be encoded"))
    });
    match encoded {
        Ok(bytes) if bytes.len() <= budget.max_output_bytes => bytes,
        Ok(_) => error_response(&EngineError::bounds(
            "output_bytes",
            "response exceeds the output byte budget",
        )),
        Err(error) => error_response(&error),
    }
}
