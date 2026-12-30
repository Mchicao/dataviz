use crate::authoring::{Operation, materialize};
use crate::coherence::validate_coherence;
use crate::interaction::{InteractionOperation, materialize_interactions};
use crate::model::SemanticModel;
use crate::presentation::{PresentationOperation, apply_presentation};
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
    pub presentation_ops: Vec<PresentationOperation>,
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
    apply_batch(request, budget, false)
}

pub fn materialize_agent_batch(
    request: BatchRequest,
    budget: &Budget,
) -> Result<Batch, EngineError> {
    apply_batch(request, budget, true)
}

fn apply_batch(request: BatchRequest, budget: &Budget, agent: bool) -> Result<Batch, EngineError> {
    check_operation_total(
        &[
            request.semantic_ops.len(),
            request.presentation_ops.len(),
            request.interaction_ops.len(),
        ],
        budget,
    )?;
    let mut semantic = materialize(&request.semantic, &request.semantic_ops, budget)?;
    let mut presentation_ops = request.presentation_ops;
    let mut removed = std::collections::HashSet::new();
    let presentation = if presentation_ops.is_empty() {
        request.presentation
    } else {
        let document = request
            .presentation
            .ok_or_else(|| EngineError::rejected("missing_document", PRESENTATION_REQUIRED))?;
        let metrics = agent.then(|| {
            request
                .semantic
                .section(crate::model::Target::Metric)
                .iter()
                .map(|m| crate::ir::id_of(m, "name"))
                .collect()
        });
        let result =
            apply_presentation(&document, &mut presentation_ops, budget, metrics.as_ref())?;
        crate::coherence::prune_deleted_scopes(&mut semantic, &document, &result);
        removed = crate::coherence::deleted_slicers(&document, &result);
        Some(result)
    };
    let mut interaction = step(
        request.interaction,
        &request.interaction_ops,
        INTERACTION_REQUIRED,
        |document, operations| materialize_interactions(document, operations, budget),
    )?;
    if let Some(doc) = &mut interaction {
        crate::coherence::prune_slicer_conditions(doc, &removed);
    }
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
        presentation_ops,
        semantic,
        presentation,
        interaction,
        checked,
    })
}
