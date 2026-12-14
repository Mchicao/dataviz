use crate::authoring::{Operation, materialize};
use crate::coherence::validate_coherence;
use crate::interaction::{InteractionOperation, materialize_interactions};
use crate::model::SemanticModel;
use crate::presentation::{PresentationOperation, materialize_presentation};
use crate::value::{Budget, EngineError};
use serde_json::Value;

pub const PRESENTATION_REQUIRED: &str =
    "presentation_ops require a PresentationIR on the document head";
pub const INTERACTION_REQUIRED: &str =
    "interaction_ops require an InteractionIR on the document head";

pub struct BatchRequest {
    pub semantic: SemanticModel,
    pub presentation: Option<Value>,
    pub interaction: Option<Value>,
    pub semantic_ops: Vec<Operation>,
    pub presentation_ops: Vec<PresentationOperation>,
    pub interaction_ops: Vec<InteractionOperation>,
}

pub struct Batch {
    pub semantic: SemanticModel,
    pub presentation: Option<Value>,
    pub interaction: Option<Value>,
    pub checked: Option<Value>,
}

pub fn check_operation_total(counts: &[usize], budget: &Budget) -> Result<(), EngineError> {
    let total = counts
        .iter()
        .try_fold(0usize, |sum, count| sum.checked_add(*count));
    if total.is_none_or(|total| total > budget.max_operations) {
        return Err(EngineError::bounds(
            "operations",
            "request exceeds the operation budget",
        ));
    }
    Ok(())
}

fn step<T>(
    document: Option<Value>,
    operations: &[T],
    required: &'static str,
    apply: impl FnOnce(&Value, &[T]) -> Result<Value, EngineError>,
) -> Result<Option<Value>, EngineError> {
    if operations.is_empty() {
        return Ok(document);
    }
    let Some(document) = document else {
        return Err(EngineError::rejected("missing_document", required));
    };
    apply(&document, operations).map(Some)
}

pub fn materialize_batch(request: BatchRequest, budget: &Budget) -> Result<Batch, EngineError> {
    check_operation_total(
        &[
            request.semantic_ops.len(),
            request.presentation_ops.len(),
            request.interaction_ops.len(),
        ],
        budget,
    )?;
    let semantic = materialize(&request.semantic, &request.semantic_ops, budget)?;
    let presentation = step(
        request.presentation,
        &request.presentation_ops,
        PRESENTATION_REQUIRED,
        |document, operations| materialize_presentation(document, operations, budget),
    )?;
    let interaction = step(
        request.interaction,
        &request.interaction_ops,
        INTERACTION_REQUIRED,
        |document, operations| materialize_interactions(document, operations, budget),
    )?;
    let checked = if presentation.is_some() || interaction.is_some() {
        Some(validate_coherence(
            &semantic,
            presentation.as_ref(),
            interaction.as_ref(),
        )?)
    } else {
        None
    };
    Ok(Batch {
        semantic,
        presentation,
        interaction,
        checked,
    })
}
