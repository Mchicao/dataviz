use dataviz_knowledge_projection::plan;
use dataviz_semantic_authoring::{interaction, model, presentation};

#[test]
fn projection_accepts_exactly_the_keys_that_authoring_writes() {
    for (projected, authored) in [
        (plan::SEMANTIC_MODEL_KEYS, model::MODEL_KEYS),
        (plan::ENTITY_KEYS, model::ENTITY_KEYS),
        (plan::GRAIN_KEYS, model::GRAIN_KEYS),
        (plan::FIELD_KEYS, model::FIELD_KEYS),
        (plan::RELATIONSHIP_KEYS, model::RELATIONSHIP_KEYS),
        (plan::JOIN_KEY_MODES, model::JOIN_KEY_MODES),
        (plan::METRIC_KEYS, model::METRIC_KEYS),
        (plan::PARAMETER_KEYS, model::PARAMETER_KEYS),
        (plan::FILTER_KEYS, model::FILTER_KEYS),
        (plan::RLS_KEYS, model::RLS_KEYS),
        (plan::EXPRESSION_KEYS, model::EXPRESSION_KEYS),
        (plan::PRESENTATION_IR_KEYS, presentation::DOCUMENT_KEYS),
        (plan::PRESENTATION_PAGE_KEYS, presentation::PAGE_KEYS),
        (plan::DATA_BINDING_KEYS, presentation::BINDING_KEYS),
        (plan::THEME_KEYS, presentation::THEME_KEYS),
        (plan::ACCESSIBILITY_KEYS, presentation::ACCESSIBILITY_KEYS),
        (plan::VISUAL_KEYS, presentation::VISUAL_KEYS),
        (plan::GEOMETRY_KEYS, presentation::GEOMETRY_KEYS),
        (plan::INTERACTION_IR_KEYS, interaction::DOCUMENT_KEYS),
        (plan::INTERACTION_PAGE_KEYS, interaction::PAGE_KEYS),
        (plan::INTERACTION_FILTER_KEYS, interaction::FILTER_KEYS),
        (plan::SELECTION_KEYS, interaction::SELECTION_KEYS),
        (plan::CROSS_FILTER_KEYS, interaction::CROSS_FILTER_KEYS),
        (plan::DRILL_KEYS, interaction::DRILL_KEYS),
        (plan::TOOLTIP_KEYS, interaction::TOOLTIP_KEYS),
        (plan::NAVIGATION_KEYS, interaction::NAVIGATION_KEYS),
    ] {
        assert_eq!(projected, authored);
    }
}
