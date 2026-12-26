use std::collections::BTreeSet;

use dataviz_custom_visual::{DEFAULT_QUERY_CELL_BUDGET, DEFAULT_RENDER_UNIT_BUDGET};
use dataviz_semantic_authoring::coherence::{
    CUSTOM_VISUAL_SPEC_PROPERTY, parse_custom_visual_cost_spec,
};
use dataviz_semantic_authoring::ir::numeric;
use dataviz_semantic_authoring::presentation::{PresentationTarget, validate_presentation};
use dataviz_semantic_authoring::value::{Object, string, text};
use dataviz_semantic_authoring::{
    CostBudgets, DEFAULT_BUDGET, PresentationOperation, SemanticModel, Target,
    estimate_presentation_operations, materialize_presentation, parse_presentation,
    validate_coherence,
};
use dataviz_service_core::ServiceResult;
use dataviz_service_insight::agent_tools::assistant_error;
use dataviz_service_insight::{
    AssistantRequest, ModelProvider, ModelReply, ZaiSettings, reported_token_usage,
};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::prompt::SYSTEM_PROMPT;

const VISUAL_INTENTS: &[&str] = &[
    "bar",
    "column",
    "line",
    "area",
    "pie",
    "donut",
    "kpi_card",
    "table",
    "text_box",
    "custom_visual",
];

const QUANTITATIVE_ROLES: &[&str] = &["value", "y_axis", "size", "label", "comparison_metric"];

struct Context {
    semantic: SemanticModel,
    presentation: Value,
    page: Value,
    fields: BTreeSet<String>,
    measures: BTreeSet<String>,
    field_types: Object,
}

struct Proposal {
    reply: String,
    presentation: Value,
    cost_report: Value,
}

pub fn parse_request(raw: &[u8]) -> Option<AssistantRequest> {
    let document: Value = serde_json::from_slice(raw).ok()?;
    let object = document.as_object()?;
    let messages_are_objects = object.get("history").is_none_or(|history| {
        history
            .as_array()
            .is_some_and(|messages| messages.iter().all(Value::is_object))
    });
    if !messages_are_objects
        || !object.get("semantic_model")?.is_object()
        || !object.get("presentation")?.is_object()
    {
        return None;
    }
    let request: AssistantRequest = serde_json::from_value(document).ok()?;
    request.validate().ok()?;
    Some(request)
}

pub async fn propose(
    request: &AssistantRequest,
    settings: &ZaiSettings,
    provider: &dyn ModelProvider,
) -> ServiceResult<Value> {
    let context = Context::parse(request)
        .ok_or_else(|| assistant_error("El contexto del dashboard no es válido.", 400))?;
    let result = provider
        .complete(settings, &provider_payload(request, &context))
        .await?;
    let proposal_id = format!("zai-{}", Uuid::new_v4());
    let usage = reported_token_usage(&result);
    tracing::info!(
        generation_id = %proposal_id,
        model = %request.model,
        thinking = %request.thinking,
        usage = %usage,
        "assistant_token_usage"
    );
    let proposal = build_proposal(&result, request, &context).ok_or_else(|| {
        assistant_error(
            "La respuesta del modelo no produjo una propuesta válida. No se aplicó ningún cambio.",
            502,
        )
    })?;
    Ok(json!({
        "proposal_id": proposal_id,
        "reply": proposal.reply,
        "base_version": request.base_version,
        "model": request.model,
        "thinking": request.thinking,
        "presentation": proposal.presentation,
        "cost_report": proposal.cost_report,
        "usage": usage,
    }))
}

impl Context {
    fn parse(request: &AssistantRequest) -> Option<Self> {
        let semantic = SemanticModel::parse(&request.semantic_model).ok()?;
        let presentation = parse_presentation(&request.presentation).ok()?;
        validate_presentation(&presentation).ok()?;
        let page = presentation["pages"]
            .as_array()?
            .iter()
            .find(|page| text(page, "page_id") == request.page_id)?
            .clone();
        let mut fields = BTreeSet::new();
        let mut field_types = Object::new();
        for field in semantic
            .section(Target::Entity)
            .iter()
            .filter_map(|entity| entity["fields"].as_array())
            .flatten()
        {
            let name = text(field, "name");
            fields.insert(name.to_owned());
            field_types.insert(name.to_owned(), field["data_type"].clone());
        }
        let measures = semantic
            .section(Target::Metric)
            .iter()
            .map(|metric| text(metric, "name").to_owned())
            .collect();
        Some(Self {
            semantic,
            presentation,
            page,
            fields,
            measures,
            field_types,
        })
    }
}

fn provider_payload(request: &AssistantRequest, context: &Context) -> Value {
    let user = json!({
        "context": {
            "fields": context.fields,
            "measures": context.measures,
            "field_types": context.field_types,
            "page": context.page,
            "selected_visual_id": request.selected_visual_id,
        },
        "message": request.prompt,
    });
    let mut messages = vec![json!({"role": "system", "content": SYSTEM_PROMPT})];
    messages.extend(
        request
            .history
            .iter()
            .map(|message| json!({"role": message.role, "content": message.content})),
    );
    messages.push(json!({"role": "user", "content": user.to_string()}));
    json!({
        "model": request.model,
        "thinking": {"type": "enabled"},
        "reasoning_effort": request.thinking,
        "max_tokens": 8192,
        "response_format": {"type": "json_object"},
        "stream": false,
        "messages": messages,
    })
}

fn build_proposal(
    result: &Value,
    request: &AssistantRequest,
    context: &Context,
) -> Option<Proposal> {
    let reply = parse_reply(result)?;
    let mut operations = reply
        .presentation_ops
        .iter()
        .map(PresentationOperation::parse)
        .collect::<Result<Vec<_>, _>>()
        .ok()?;
    for operation in &mut operations {
        match &operation.target {
            PresentationTarget::Visual { page_id } if *page_id == request.page_id => {}
            _ => return None,
        }
        if let Some(visual) = operation.payload.as_mut() {
            prepare_visual(visual, context)?;
        }
    }
    let presentation =
        materialize_presentation(&context.presentation, &operations, &DEFAULT_BUDGET).ok()?;
    validate_coherence(&context.semantic, Some(&presentation), None).ok()?;
    let cost_report = estimate_presentation_operations(
        &operations,
        CostBudgets {
            render_unit_budget: DEFAULT_RENDER_UNIT_BUDGET,
            query_cell_budget: DEFAULT_QUERY_CELL_BUDGET,
        },
    )
    .ok()?;
    Some(Proposal {
        reply: reply.reply,
        presentation,
        cost_report,
    })
}

fn parse_reply(result: &Value) -> Option<ModelReply> {
    let choice = result["choices"].as_array()?.first()?;
    if choice["finish_reason"].as_str() != Some("stop") {
        return None;
    }
    let content: Value = serde_json::from_str(choice["message"]["content"].as_str()?).ok()?;
    if !content.is_object() {
        return None;
    }
    let reply: ModelReply = serde_json::from_value(content).ok()?;
    reply.validate().ok()?;
    Some(reply)
}

fn prepare_visual(visual: &mut Value, context: &Context) -> Option<()> {
    let intent = text(visual, "intent");
    if !VISUAL_INTENTS.contains(&intent) {
        return None;
    }
    let supplied = visual["properties"].as_object()?;
    let custom = intent == "custom_visual";
    if custom {
        parse_custom_visual_cost_spec(supplied.get(CUSTOM_VISUAL_SPEC_PROPERTY)?).ok()?;
    }
    let roles = data_roles(visual, custom, context)?;
    if !inside_canvas(&visual["geometry"], &context.page) {
        return None;
    }
    let visual_id = text(visual, "visual_id");
    let editor_name = context.page["visuals"]
        .as_array()?
        .iter()
        .find(|existing| text(existing, "visual_id") == visual_id)
        .and_then(|existing| existing["properties"].get("editor_name").cloned())
        .unwrap_or_else(|| string(visual_id));
    let show_title = supplied
        .get("editor_show_title")
        .map_or(intent != "text_box", |shown| *shown != Value::Bool(false));
    let mut properties: Object = supplied
        .iter()
        .filter(|(key, _)| !key.starts_with("editor_"))
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect();
    properties.insert("editor_name".to_owned(), editor_name);
    properties.insert("editor_data_roles".to_owned(), Value::Object(roles));
    properties.insert("editor_show_title".to_owned(), Value::Bool(show_title));
    visual["properties"] = Value::Object(properties);
    Some(())
}

fn data_roles(visual: &Value, custom: bool, context: &Context) -> Option<Object> {
    let mut roles = Object::new();
    for binding in visual["bindings"].as_array()? {
        let field = text(binding, "field_name");
        let role = text(binding, "role");
        let is_field = context.fields.contains(field);
        let is_measure = context.measures.contains(field);
        if !is_field && !is_measure {
            return None;
        }
        let key = if role == "x_axis" && !custom {
            "category"
        } else {
            role
        };
        let source = if is_measure && (QUANTITATIVE_ROLES.contains(&role) || !is_field) {
            "measure"
        } else {
            "field"
        };
        roles.insert(key.to_owned(), string(format!("{source}:{field}")));
    }
    Some(roles)
}

fn inside_canvas(geometry: &Value, page: &Value) -> bool {
    let [x, y, width, height] = ["x", "y", "width", "height"].map(|key| numeric(&geometry[key]));
    [x, y, width, height].iter().all(|value| value.is_finite())
        && width > 0.0
        && height > 0.0
        && x >= 0.0
        && y >= 0.0
        && x + width <= numeric(&page["width"])
        && y + height <= numeric(&page["height"])
}
